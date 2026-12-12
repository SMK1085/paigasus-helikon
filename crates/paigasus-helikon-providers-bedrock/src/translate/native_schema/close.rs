//! Steps 6 to 8 of the closed-schema transform (R2.4 steps 6 to 8, R2.5).
//!
//! [`close`] runs after step 2 (`finish`) on the root and on each kept root entry. It works
//! top-down on each node, then on the children that the node keeps.
//!
//! - Step 6: a node with an `anyOf` source keeps only these annotations beside it: `title`,
//!   `description` and `default`. Step 1 already removed `$schema`. In a distributed node, these
//!   are the annotations of the parent. Each branch keeps its own annotations.
//! - Step 7: a node with an object keyword and no `type` gets `type: "object"`. A node whose type
//!   set has no `object` loses its object keywords.
//! - Step 8: each object node is closed. A free object is a node that had no close and has no
//!   `properties` key. Its input pointer goes into `Report::closed_free_objects`.
//! - Step 8, `required`: some required names make the object part unsatisfiable. These are a
//!   name that `properties` does not declare, a name that a merge forbade, and a name whose
//!   property accepts no value. Such a name removes `object` from the type set. The node keeps
//!   its other types. When no type is left, the node accepts no value.
//!
//! The rules of the positions (R2.5 and the controller rulings A to C):
//!
//! - An `Any` node at the root, at a kept entry, as a property value or as `items` gives
//!   `schema` (`REMEDY_ANY`).
//! - Step 5 leaves a source only where it does not distribute it. When such a source has an
//!   `Any` branch, the `anyOf` node accepts every value. It gives `schema` at its own pointer.
//! - A node that accepts no value is removed in two positions: as a branch and as an optional
//!   property. The closed object then rejects the name of a removed property. In other
//!   positions, the node gives an error.
//! - The error of a node that accepts no value depends on the cause. A node from an earlier step
//!   gives `schema` (`REMEDY_NEVER`). A missing name that a merge forbade gives `allOf`
//!   (`REMEDY_COMPOSITION`). Another missing name gives `required` (`REMEDY_REQUIRED`). A
//!   required property that accepts no value gives the error of that property.
//! - A removed branch goes into `Report::removed_branches`. The pointer of a branch that step 5
//!   made is the joined pointer of its combination (`" + "`).
//! - When every branch of a source is removed, the node gives `anyOf` (`REMEDY_COMPOSITION`). In
//!   a branch, the node accepts no value instead, and the outer source removes it.
//! - A removed node is reported by its own pointer only. The pointers inside it (removed
//!   branches and free objects) are not reported, as in step 5.
//!
//! A kept plain `$ref` node is not changed: its entry is closed on its own. An `allOf` member
//! after step 3 is a leaf (no object keyword), so it is not changed either.

use std::collections::BTreeSet;
use std::mem;

use super::error::{
    frame, Frame, UnsupportedSchema, REMEDY_ANY, REMEDY_COMPOSITION, REMEDY_NEVER, REMEDY_REQUIRED,
};
use super::node::{JsonType, Mark, Node, Properties, TypeSet, ANNOTATIONS};
use super::pipeline::Report;

/// The annotations that the API accepts beside `anyOf` (cases 15, 16, 17, 34). `$schema` is
/// removed in step 1.
const ANNOTATIONS_BESIDE_ANY_OF: [&str; 3] = ["title", "description", "default"];

/// The position of a node for the rules of R2.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Position {
    /// The root of the output.
    Root,
    /// A property value. `required` is `true` when the parent requires the name.
    Property {
        /// The parent requires the name.
        required: bool,
    },
    /// The `items` schema.
    Items,
    /// An `anyOf` branch.
    Branch,
    /// A kept root entry. It has the rules of `Root`.
    Entry,
}

/// The result of steps 6 to 8 at one node.
enum Outcome {
    /// The closed node (boxed: a node is much larger than the error).
    Node(Box<Node>),
    /// The node accepts no value. The error applies where no parent can remove the node.
    Never(UnsupportedSchema),
}

/// Steps 6 to 8 on the subtree of `n` at the position `position`.
///
/// Returns the node. In a branch and in an optional property, the result can be `Never`: the
/// caller removes it.
///
/// # Errors
///
/// Gives `schema`, `required`, `allOf` or `anyOf` for a node that the position cannot remove
/// (see the module documentation).
pub(super) fn close(
    n: Node,
    position: Position,
    report: &mut Report,
) -> Result<Node, UnsupportedSchema> {
    let origin = n.origin.clone();
    match visit(n, position, report)? {
        Outcome::Node(n) => Ok(*n),
        Outcome::Never(e) => match position {
            Position::Branch | Position::Property { required: false } => Ok(Node::never(&origin)),
            _ => Err(e),
        },
    }
}

/// Steps 6 to 8 on `n`. A node that accepts no value is returned as [`Outcome::Never`] with its
/// error; the caller decides.
fn visit(n: Node, position: Position, report: &mut Report) -> Result<Outcome, UnsupportedSchema> {
    let _frame = Frame::enter(frame::VISIT, &n.origin)?;
    match n.mark {
        Mark::Any => {
            if position == Position::Branch {
                // The parent source gives the error at its own pointer.
                return Ok(Outcome::Node(Box::new(n)));
            }
            return Err(UnsupportedSchema::new("schema", &n.origin, REMEDY_ANY));
        }
        Mark::Never => {
            return Ok(Outcome::Never(UnsupportedSchema::new(
                "schema",
                &n.origin,
                REMEDY_NEVER,
            )));
        }
        Mark::Schema => {}
    }
    let mut n = n;
    if n.reference.is_some() {
        return Ok(Outcome::Node(Box::new(n)));
    }

    // Step 6.
    if !n.any_of.is_empty() {
        n.keywords.retain(|k, _| {
            !ANNOTATIONS.contains(&k.as_str()) || ANNOTATIONS_BESIDE_ANY_OF.contains(&k.as_str())
        });
    }

    // Step 7.
    let object_keywords = n.properties.is_some()
        || n.required.is_some()
        || n.closed
        || n.unevaluated_closed
        || !n.forbidden.is_empty();
    if object_keywords && n.types.is_none() {
        n.types = Some(TypeSet(BTreeSet::from([JsonType::Object])));
    }
    if !is_object(&n) {
        drop_object_keywords(&mut n);
    }

    // Step 8, `required`, before the children: a required name that the object cannot have.
    if is_object(&n) {
        if let Some(e) = unsatisfiable_name(&n) {
            if let Some(never) = remove_object(&mut n, e) {
                return Ok(never);
            }
        }
    }

    // The reports of this subtree. A removed node reports only its own pointer.
    let mut local = Report::default();

    // Step 8, the close.
    if is_object(&n) {
        if !n.closed && !n.unevaluated_closed && n.properties.is_none() {
            push_once(&mut local.closed_free_objects, &n.origin);
        }
        if n.all_of.is_empty() && n.any_of.is_empty() {
            n.unevaluated_closed = false;
            n.closed = true;
        } else if !n.unevaluated_closed {
            n.closed = true;
        }
        n.forbidden.clear();
    }

    // The properties. A required property that step 8 makes `Never` removes `object` too.
    if let Some(props) = n.properties.take() {
        let required = n.required.clone().unwrap_or_default();
        let mut out = Properties::new();
        let mut failed = None;
        for (name, p) in props {
            let is_required = required.contains(&name);
            let position = Position::Property {
                required: is_required,
            };
            match visit(p, position, &mut local)? {
                Outcome::Node(p) => {
                    out.insert(name, *p);
                }
                // An optional property: the closed object rejects the name.
                Outcome::Never(_) if !is_required => {}
                Outcome::Never(e) => {
                    failed.get_or_insert(e);
                }
            }
        }
        n.properties = Some(out);
        if let Some(e) = failed {
            // The object part is gone, with every report from inside it.
            local = Report::default();
            if let Some(never) = remove_object(&mut n, e) {
                return Ok(never);
            }
        }
    }
    if let Some(items) = n.items.take() {
        match visit(*items, Position::Items, &mut local)? {
            Outcome::Node(i) => n.items = Some(i),
            Outcome::Never(e) => return Err(e),
        }
    }
    for source in &mut n.any_of {
        // A source that step 5 did not distribute, with an `Any` branch, accepts every value.
        if source.branches.iter().any(|b| b.mark == Mark::Any) {
            return Err(UnsupportedSchema::new("schema", &n.origin, REMEDY_ANY));
        }
        let pointers: Vec<String> = (0..source.branches.len())
            .map(|i| source.pointer(i).to_owned())
            .collect();
        let mut kept = Vec::new();
        let mut kept_pointers = Vec::new();
        for (b, pointer) in mem::take(&mut source.branches).into_iter().zip(pointers) {
            match visit(b, Position::Branch, &mut local)? {
                Outcome::Node(b) => {
                    kept.push(*b);
                    kept_pointers.push(pointer);
                }
                Outcome::Never(_) => push_once(&mut local.removed_branches, &pointer),
            }
        }
        if kept.is_empty() {
            let e = UnsupportedSchema::new("anyOf", &n.origin, REMEDY_COMPOSITION);
            if position == Position::Branch {
                return Ok(Outcome::Never(e));
            }
            return Err(e);
        }
        source.branches = kept;
        if !source.pointers.is_empty() {
            source.pointers = kept_pointers;
        }
    }
    for p in local.removed_branches {
        push_once(&mut report.removed_branches, &p);
    }
    for p in local.closed_free_objects {
        push_once(&mut report.closed_free_objects, &p);
    }
    Ok(Outcome::Node(Box::new(n)))
}

/// The error for the first required name that the object node `n` cannot have, or `None`.
///
/// The order: a name that a merge forbade (`allOf`), a name that `properties` does not declare
/// (`required`), a property that accepts no value (`schema` at the property).
fn unsatisfiable_name(n: &Node) -> Option<UnsupportedSchema> {
    let required = n.required.as_ref()?;
    let props = n.properties.as_ref();
    if required.iter().any(|name| n.forbidden.contains(name)) {
        return Some(UnsupportedSchema::new(
            "allOf",
            &n.origin,
            REMEDY_COMPOSITION,
        ));
    }
    if required
        .iter()
        .any(|name| props.is_none_or(|p| !p.contains_key(name)))
    {
        return Some(UnsupportedSchema::new(
            "required",
            &n.origin,
            REMEDY_REQUIRED,
        ));
    }
    required
        .iter()
        .filter_map(|name| props.and_then(|p| p.get(name)))
        .find(|p| p.mark == Mark::Never)
        .map(|p| UnsupportedSchema::new("schema", &p.origin, REMEDY_NEVER))
}

/// Remove `object` and the object keywords from `n`. Return [`Outcome::Never`] with the error
/// `e` when no type is left.
fn remove_object(n: &mut Node, e: UnsupportedSchema) -> Option<Outcome> {
    if let Some(t) = &mut n.types {
        t.0.remove(&JsonType::Object);
    }
    drop_object_keywords(n);
    n.types
        .as_ref()
        .is_some_and(TypeSet::is_empty)
        .then_some(Outcome::Never(e))
}

/// Return `true` when the type set of `n` has `object`.
fn is_object(n: &Node) -> bool {
    n.types
        .as_ref()
        .is_some_and(|t| t.contains(JsonType::Object))
}

/// Remove the object keywords of `n`. They do not apply when the type set has no `object`.
fn drop_object_keywords(n: &mut Node) {
    n.properties = None;
    n.required = None;
    n.closed = false;
    n.unevaluated_closed = false;
    n.forbidden.clear();
}

/// Push `pointer` when the list does not have it yet.
fn push_once(list: &mut Vec<String>, pointer: &str) {
    if !list.iter().any(|p| p == pointer) {
        list.push(pointer.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::native_schema::node::parse;
    use crate::translate::native_schema::pipeline::{t, upto};
    use serde_json::{json, Value};

    /// Steps 0 to 8. An `Ok` result must also pass step 9: `t` runs `transform` and
    /// `check_subset`, and its result must be the same.
    fn t8(s: Value) -> Result<(Value, Report), (&'static str, String)> {
        let out = upto(&s, 8).map_err(|e| (e.keyword, e.pointer))?;
        let full = t(&s);
        assert_eq!(full.schema, out.0, "{s}");
        assert_eq!(full.removed_branches, out.1.removed_branches, "{s}");
        assert_eq!(full.closed_free_objects, out.1.closed_free_objects, "{s}");
        Ok(out)
    }

    // The tests of the brief.

    #[test]
    fn open_schemars_case_08_gives_probe_case_18() {
        let s = json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"oneOf":[
            {"properties":{"type":{"type":"string","const":"A"},"x":{"type":"string"}},"required":["type","x"]},
            {"properties":{"type":{"type":"string","const":"B"},"y":{"type":"number"}},"required":["type","y"]}]});
        let case18 = json!({"anyOf":[
            {"type":"object","properties":{"id":{"type":"string"},"type":{"type":"string","const":"A"},"x":{"type":"string"}},"required":["id","type","x"],"additionalProperties":false},
            {"type":"object","properties":{"id":{"type":"string"},"type":{"type":"string","const":"B"},"y":{"type":"number"}},"required":["id","type","y"],"additionalProperties":false}]});
        assert_eq!(t8(s).unwrap().0, case18);
    }
    #[test]
    fn cases_06_and_07_as_written_give_all_of_error() {
        let c06 = json!({"allOf":[{"type":"object","properties":{"a":{"type":"string"}},"required":["a"],"additionalProperties":false},
                                  {"type":"object","properties":{"b":{"type":"string"}},"required":["b"],"additionalProperties":false}]});
        let c07 = json!({"type":"object","additionalProperties":false,"allOf":[{"properties":{"a":{"type":"string"}},"required":["a"]},
                                  {"properties":{"b":{"type":"string"}},"required":["b"]}]});
        assert_eq!(t8(c06).unwrap_err(), ("allOf", "#".into()));
        assert_eq!(t8(c07).unwrap_err(), ("allOf", "#".into()));
    }
    #[test]
    fn case_01_and_case_13_get_a_type_and_a_close() {
        let v = t8(json!({"type":"object","properties":{"p":{"properties":{"a":{"type":"string"}},"required":["a"]}},"required":["p"]})).unwrap().0;
        assert_eq!(
            v["properties"]["p"],
            json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a"],"additionalProperties":false})
        );
        let v = t8(json!({"type":"object","properties":{"d":{"$ref":"#/$defs/D"}},"$defs":{"D":{"properties":{"a":{"type":"string"}}}}})).unwrap().0;
        assert_eq!(
            v["$defs"]["D"],
            json!({"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false})
        );
    }
    #[test]
    fn bare_object_is_closed_and_reported() {
        let (v, r) = t8(json!({"type":"object","properties":{"meta":{"type":"object"},"e":{"type":"object","properties":{}}}})).unwrap();
        assert_eq!(
            v["properties"]["meta"],
            json!({"type":"object","additionalProperties":false})
        );
        assert_eq!(
            v["properties"]["e"],
            json!({"type":"object","properties":{},"additionalProperties":false})
        );
        assert_eq!(r.closed_free_objects, ["/properties/meta"]);
    }
    #[test]
    fn forbidden_required_name_removes_only_object() {
        // challenge (g)
        let v = t8(json!({"type":"object","properties":{"o":{"allOf":[
            {"type":["object","null"],"additionalProperties":false,"properties":{"a":{"type":"string"}}},
            {"properties":{"b":{"type":"string"}},"required":["b"]}]}}}))
        .unwrap()
        .0;
        assert_eq!(v["properties"]["o"], json!({"type":"null"}));
    }
    #[test]
    fn standalone_undeclared_required_name_gives_required_error() {
        // challenge (h)
        assert_eq!(
            t8(json!({"properties":{"a":{"type":"string"}},"required":["a","b"]})).unwrap_err(),
            ("required", "#".into())
        );
    }
    #[test]
    fn annotations_beside_any_of() {
        let v = t8(json!({"title":"T","description":"D","default":null,"examples":[1],"deprecated":true,"anyOf":[{"type":"string"},{"type":"null"}]})).unwrap().0;
        assert_eq!(
            v,
            json!({"title":"T","description":"D","default":null,"anyOf":[{"type":"string"},{"type":"null"}]})
        );
    }
    #[test]
    fn distributed_node_keeps_parent_description_on_any_of_and_branch_descriptions() {
        let v = t8(json!({"description":"parent","type":"object","properties":{"id":{"type":"string"}},
            "oneOf":[{"description":"a","properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]})).unwrap().0;
        assert_eq!(v["description"], json!("parent"));
        assert_eq!(v["anyOf"][0]["description"], json!("a"));
        assert!(v["anyOf"][1].get("description").is_none());
    }
    #[test]
    fn non_object_type_drops_object_keywords() {
        assert_eq!(
            t8(json!({"type":"string","properties":{"a":{"type":"string"}},"required":["a"]}))
                .unwrap()
                .0,
            json!({"type":"string"})
        );
    }
    #[test]
    fn never_property_is_removed_when_optional_and_an_error_when_required() {
        let v = t8(json!({"type":"object","properties":{"a":false,"b":{"type":"string"}}}))
            .unwrap()
            .0;
        assert_eq!(
            v["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["b"]
        );
        assert_eq!(
            t8(json!({"type":"object","properties":{"a":false},"required":["a"]})).unwrap_err(),
            ("schema", "/properties/a".into())
        );
    }
    #[test]
    fn any_positions_give_schema_error() {
        assert_eq!(t8(json!({})).unwrap_err(), ("schema", "#".into()));
        assert_eq!(
            t8(json!({"type":"object","properties":{"v":{"description":"d"}}})).unwrap_err(),
            ("schema", "/properties/v".into())
        );
        assert_eq!(
            t8(json!({"type":"object","properties":{"v":{"default":null}}})).unwrap_err(),
            ("schema", "/properties/v".into())
        );
        assert_eq!(
            t8(json!({"type":"object","properties":{"l":{"type":"array","items":true}}}))
                .unwrap_err(),
            ("schema", "/properties/l/items".into())
        );
    }
    #[test]
    fn never_root_and_items_give_schema_error() {
        assert_eq!(t8(json!(false)).unwrap_err(), ("schema", "#".into()));
        assert_eq!(
            t8(json!({"type":"object","properties":{"l":{"type":"array","items":false}}}))
                .unwrap_err(),
            ("schema", "/properties/l/items".into())
        );
    }

    // Further tests.

    #[test]
    fn close_in_a_branch_gives_never_and_no_error() {
        let s = json!({"type":"object","properties":{"a":{"type":"string"}},"required":["b"]});
        let n = parse(&s, &s, "/anyOf/0", false).unwrap();
        let mut r = Report::default();
        let out = close(n.clone(), Position::Branch, &mut r).unwrap();
        assert_eq!(out.mark, Mark::Never);
        let e = close(n, Position::Entry, &mut r).unwrap_err();
        assert_eq!((e.keyword, e.pointer.as_str()), ("required", "/anyOf/0"));
    }
    #[test]
    fn never_branch_is_removed_and_reported() {
        let (v, r) = t8(json!({"type":"object","properties":{"v":{"oneOf":[
            {"type":"string"},
            {"type":"object","properties":{"a":{"type":"string"}},"required":["b"]},
            false]}}}))
        .unwrap();
        assert_eq!(v["properties"]["v"], json!({"anyOf":[{"type":"string"}]}));
        assert_eq!(
            r.removed_branches,
            ["/properties/v/oneOf/1", "/properties/v/oneOf/2"]
        );
    }
    #[test]
    fn all_branches_removed_gives_any_of_error() {
        // Task 8 owns the rule "all branches removed" for a source that step 5 does not
        // distribute.
        assert_eq!(
            t8(json!({"type":"object","properties":{"v":{"anyOf":[
                false,{"type":"object","required":["x"]}]}}}))
            .unwrap_err(),
            ("anyOf", "/properties/v".into())
        );
        // In a branch, the nested node is removed instead, and the outer report names it.
        let (v, r) = t8(json!({"type":"object","properties":{"v":{"anyOf":[
            {"anyOf":[false,{"type":"object","required":["x"]}]},{"type":"null"}]}}}))
        .unwrap();
        assert_eq!(v["properties"]["v"], json!({"anyOf":[{"type":"null"}]}));
        assert_eq!(r.removed_branches, ["/properties/v/anyOf/0"]);
    }
    #[test]
    fn nested_any_branch_of_a_source_that_is_not_distributed_gives_schema_error() {
        // Re-review N2: the inner `{}` is kept by step 5; the inner `anyOf` accepts every value.
        assert_eq!(
            t8(json!({"type":"object","properties":{"v":{"anyOf":[
                {"anyOf":[{},{"type":"string"}]},{"type":"null"}]}}}))
            .unwrap_err(),
            ("schema", "/properties/v/anyOf/0".into())
        );
    }
    #[test]
    fn kept_entry_with_an_any_branch_gives_schema_error() {
        // Re-review N2: a kept entry has the root rules.
        assert_eq!(
            t8(
                json!({"type":"object","properties":{"d":{"$ref":"#/$defs/D"}},
                "$defs":{"D":{"anyOf":[{"type":"string"},{}]}}})
            )
            .unwrap_err(),
            ("schema", "/$defs/D".into())
        );
    }
    #[test]
    fn kept_entry_with_an_undeclared_required_name_gives_required_error() {
        assert_eq!(
            t8(
                json!({"type":"object","properties":{"d":{"$ref":"#/$defs/D"}},
                "$defs":{"D":{"properties":{"a":{"type":"string"}},"required":["b"]}}})
            )
            .unwrap_err(),
            ("required", "/$defs/D".into())
        );
    }
    #[test]
    fn any_ref_target_in_a_source_gives_schema_error() {
        // Task 7 decision 3: `finish` inlines a `$ref` branch whose target accepts every value.
        assert_eq!(
            t8(json!({"type":"object","properties":{"v":{"anyOf":[{"$ref":"#/$defs/V"},{"type":"null"}]}},
                "$defs":{"V":{"description":"any"}}}))
            .unwrap_err(),
            ("schema", "/properties/v".into())
        );
    }
    #[test]
    fn optional_never_property_is_removed_and_the_object_stays_closed() {
        // Ruling C: from a merge (two `const` values) and from step 8.
        let v = t8(
            json!({"type":"object","properties":{"k":{"const":"A"},"b":{"type":"string"},
            "o":{"type":"object","required":["x"]}},
            "allOf":[{"properties":{"k":{"const":"B"}}}]}),
        )
        .unwrap()
        .0;
        assert_eq!(
            v,
            json!({"type":"object","properties":{"b":{"type":"string"}},"additionalProperties":false})
        );
    }
    #[test]
    fn branch_with_conflicting_const_on_a_required_property_is_removed() {
        // Ruling A: the branch pointer is the joined pointer of the combination (ruling D).
        let (v, r) = t8(
            json!({"type":"object","properties":{"kind":{"const":"A"}},"required":["kind"],
            "oneOf":[{"properties":{"kind":{"const":"B"},"y":{"type":"string"}}},
                     {"properties":{"x":{"type":"string"}}}]}),
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"anyOf":[{"type":"object","properties":{"kind":{"const":"A"},"x":{"type":"string"}},
                "required":["kind"],"additionalProperties":false}]})
        );
        assert_eq!(r.removed_branches, ["/oneOf/0"]);
        // Every branch removed: the `anyOf` error.
        assert_eq!(
            t8(json!({"type":"object","properties":{"kind":{"const":"A"}},"required":["kind"],
                "oneOf":[{"properties":{"kind":{"const":"B"}}},{"properties":{"kind":{"const":"C"}}}]}))
            .unwrap_err(),
            ("anyOf", "#".into())
        );
    }
    #[test]
    fn conflicting_const_on_a_required_property_of_a_nullable_object_leaves_null() {
        // Ruling B (challenge item g).
        let v = t8(
            json!({"type":"object","properties":{"o":{"type":["object","null"],
            "properties":{"k":{"const":"A"}},"required":["k"],
            "allOf":[{"properties":{"k":{"const":"B"}}}]}}}),
        )
        .unwrap()
        .0;
        assert_eq!(v["properties"]["o"], json!({"type":"null"}));
    }
    #[test]
    fn required_property_made_never_by_step_8() {
        // In a branch: the branch is removed.
        let (v, r) = t8(json!({"anyOf":[
            {"type":"object","properties":{"o":{"type":"object","required":["x"]}},"required":["o"]},
            {"type":"null"}]}))
        .unwrap();
        assert_eq!(v, json!({"anyOf":[{"type":"null"}]}));
        assert_eq!(r.removed_branches, ["/anyOf/0"]);
        // Beside `null`: only `null` is left.
        let v = t8(
            json!({"type":"object","properties":{"p":{"type":["object","null"],
            "properties":{"o":{"type":"object","required":["x"]}},"required":["o"]}}}),
        )
        .unwrap()
        .0;
        assert_eq!(v["properties"]["p"], json!({"type":"null"}));
        // Object only, outside a branch: the error of the property.
        assert_eq!(
            t8(json!({"type":"object","properties":{"o":{"type":"object","required":["x"]}},"required":["o"]}))
                .unwrap_err(),
            ("required", "/properties/o".into())
        );
    }
    #[test]
    fn unevaluated_flag_becomes_the_close_and_is_not_reported() {
        let (v, r) = t8(json!({"type":"object","properties":{
            "o":{"properties":{"a":{"type":"string"}},"unevaluatedProperties":false},
            "m":{"type":"object","additionalProperties":false},
            "u":{"unevaluatedProperties":false}}}))
        .unwrap();
        assert_eq!(
            v["properties"]["o"],
            json!({"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false})
        );
        assert_eq!(
            v["properties"]["m"],
            json!({"type":"object","additionalProperties":false})
        );
        assert_eq!(
            v["properties"]["u"],
            json!({"type":"object","additionalProperties":false})
        );
        assert!(r.closed_free_objects.is_empty());
    }
    #[test]
    fn nullable_object_and_items_are_closed() {
        let (v, r) = t8(json!({"type":"object","properties":{
            "n":{"type":["object","null"]},
            "l":{"type":"array","items":{"properties":{"a":{"type":"string"}}}}}}))
        .unwrap();
        assert_eq!(
            v["properties"]["n"],
            json!({"type":["null","object"],"additionalProperties":false})
        );
        assert_eq!(
            v["properties"]["l"]["items"],
            json!({"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false})
        );
        assert_eq!(r.closed_free_objects, ["/properties/n"]);
    }
    #[test]
    fn unproven_annotations_are_removed_beside_a_distributed_any_of() {
        let v = t8(json!({"title":"t","examples":[{}],"readOnly":true,"type":"object",
            "properties":{"id":{"type":"string"}},
            "oneOf":[{"properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]}))
        .unwrap()
        .0;
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["anyOf", "title"]);
    }
    #[test]
    fn annotations_stay_on_a_closed_object_node() {
        let v = t8(json!({"type":"object","description":"d","examples":[{}],"properties":{}}))
            .unwrap()
            .0;
        assert_eq!(
            v,
            json!({"type":"object","description":"d","examples":[{}],"properties":{},"additionalProperties":false})
        );
    }
    #[test]
    fn nested_objects_in_distributed_branches_are_closed() {
        let v = t8(json!({"type":"object","properties":{"id":{"type":"string"}},
            "oneOf":[{"properties":{"x":{"properties":{"z":{"type":"string"}}}}},{"properties":{"y":{"type":"string"}}}]}))
        .unwrap()
        .0;
        assert_eq!(
            v["anyOf"][0]["properties"]["x"],
            json!({"type":"object","properties":{"z":{"type":"string"}},"additionalProperties":false})
        );
        assert_eq!(v["anyOf"][1]["additionalProperties"], json!(false));
    }
    #[test]
    fn transform_and_upto_8_agree_and_are_deterministic() {
        let s = json!({"type":"object","properties":{"id":{"type":"string"},"meta":{"type":"object"}},
            "oneOf":[{"properties":{"x":{"type":"string"}}},{"properties":{"x":{"type":"integer"}},"required":["q"]}]});
        let (v, r) = upto(&s, 8).unwrap();
        let a = t(&s);
        let b = t(&s);
        assert_eq!(a, b);
        assert_eq!(
            serde_json::to_vec(&a.schema).unwrap(),
            serde_json::to_vec(&b.schema).unwrap()
        );
        assert_eq!(a.schema, v);
        assert_eq!(a.removed_branches, r.removed_branches);
        assert_eq!(a.closed_free_objects, r.closed_free_objects);
        assert_eq!(a.closed_free_objects, ["/properties/meta"]);
        // The second branch requires an undeclared name: step 8 removes it and reports the
        // pointer of its combination.
        assert_eq!(a.removed_branches, ["/oneOf/1"]);
    }
}
