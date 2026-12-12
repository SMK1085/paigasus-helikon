//! Step 3 of the closed-schema transform (R2.4 step 3): merge `allOf` as a conjunction.
//!
//! [`merge_all_of`] works bottom-up. It merges the children of a node first, then folds the own
//! keywords of the node (without `allOf`) and each `allOf` member, in input order, with the merge
//! `M` ([`merge`]). The semantics are the JSON Schema conjunction, not the union of structs that
//! the API uses (R2.1, R2.3).
//!
//! Rules that the `M` table of R2.4 does not state:
//!
//! - A side with a `$ref` is inlined first (with [`Defs::expand`]): a merge never keeps a `$ref`.
//! - The left side of [`merge`] is the node itself (or the fold so far). Its
//!   `unevaluatedProperties: false` sees every property that the merged node evaluates, so the
//!   flag is joined with OR. The right side is a member. Under JSON Schema its flag sees only its
//!   own properties. A member is merged bottom-up first, so when it has no `anyOf` source its flag
//!   is the same as `additionalProperties: false`, and the merge closes it. A member with the
//!   flag beside an `anyOf` source gives the error `unevaluatedProperties`, because step 5 has
//!   not distributed it. Two property schemas (and two `items` schemas) are both members in this
//!   sense.
//! - A name that a closed side does not allow is removed before its schemas are merged, and it
//!   goes into `forbidden`.
//! - When the merged type set has no `string`, an `allOf` member that holds only `pattern` or
//!   `format` (an earlier leaf conflict) is removed too: it does not apply.
//! - A merged node that is not a leaf and still has `allOf` members gives the error `allOf`.

use std::collections::BTreeSet;

use serde_json::Value;

use super::error::{frame, Budget, Frame, UnsupportedSchema, REMEDY_COMPOSITION, REMEDY_STRUCT};
use super::node::{JsonType, Mark, Node, Properties, TypeSet, ANNOTATIONS};
use super::refs::Defs;

/// Step 3: merge every `allOf` in the subtree of `n`, bottom-up.
///
/// Only tests call this function: the transform runs step 3 through `normalize` (steps 3 and 5
/// to a fixpoint). The test helper `upto(_, 2)` and the step 3 tests use it alone.
///
/// The own keywords of a node with `allOf` are folded first, then each member in input order.
/// A merge error names the origin of that node.
///
/// # Errors
///
/// Gives `allOf` for a conflict that one node cannot express, `unevaluatedProperties` for a
/// member flag beside an `anyOf` source, `$ref` from [`Defs::expand`], and `size` when the
/// runaway guard stops.
#[cfg(test)]
pub(super) fn merge_all_of(
    n: Node,
    defs: &mut Defs<'_>,
    budget: &mut Budget,
) -> Result<Node, UnsupportedSchema> {
    let mut n = n;
    if let Some(props) = n.properties.take() {
        let mut out = Properties::new();
        for (name, p) in props {
            out.insert(name, merge_all_of(p, defs, budget)?);
        }
        n.properties = Some(out);
    }
    if let Some(items) = n.items.take() {
        n.items = Some(Box::new(merge_all_of(*items, defs, budget)?));
    }
    for source in &mut n.any_of {
        let branches = std::mem::take(&mut source.branches);
        for b in branches {
            source.branches.push(merge_all_of(b, defs, budget)?);
        }
    }
    let members = std::mem::take(&mut n.all_of);
    if members.is_empty() {
        return Ok(n);
    }
    if n.mark == Mark::Schema && n.only_annotations() {
        n.mark = Mark::Any;
    }
    let start = n.origin.clone();
    let mut acc = n;
    for member in members {
        let member = merge_all_of(member, defs, budget)?;
        acc = merge(acc, member, &start, defs, budget)?;
    }
    Ok(acc)
}

/// The merge `M(a, b)` of R2.4 step 3. `a` is the node itself or the fold so far; `b` is a
/// member. A merge error names `start`. The merge adds 1 to the runaway guard, and 1 for each
/// `allOf` member that it creates.
///
/// # Errors
///
/// As [`merge_all_of`].
pub(super) fn merge(
    a: Node,
    b: Node,
    start: &str,
    defs: &mut Defs<'_>,
    budget: &mut Budget,
) -> Result<Node, UnsupportedSchema> {
    combine(a, b, false, start, defs, budget)
}

/// `M(a, b)`. With `seal_left`, the left side is a member too (two property or `items` schemas).
fn combine(
    a: Node,
    b: Node,
    seal_left: bool,
    start: &str,
    defs: &mut Defs<'_>,
    budget: &mut Budget,
) -> Result<Node, UnsupportedSchema> {
    let _frame = Frame::enter(frame::COMBINE, start)?;
    budget.add(1)?;
    let a = inline(a, defs, budget)?;
    let b = inline(b, defs, budget)?;
    if a.mark == Mark::Never || b.mark == Mark::Never {
        return Ok(Node::never(&a.origin));
    }
    let a = if seal_left { seal(a, start)? } else { a };
    let b = seal(b, start)?;
    if b.mark == Mark::Any {
        return Ok(add_annotations(a, &b));
    }
    if a.mark == Mark::Any {
        // `b` with the annotations of `a`; those of `a` win.
        let mut r = b;
        r.origin = a.origin;
        r.keywords.extend(a.keywords);
        return Ok(r);
    }
    both(a, b, start, defs, budget)
}

/// `M(a, b)` for two `Schema` sides with no `$ref`.
fn both(
    a: Node,
    b: Node,
    start: &str,
    defs: &mut Defs<'_>,
    budget: &mut Budget,
) -> Result<Node, UnsupportedSchema> {
    let _frame = Frame::enter(frame::BOTH, start)?;
    let never = || Ok(Node::never(&a.origin));

    // Row `type`.
    let types = match (a.types.clone(), b.types.clone()) {
        (Some(x), Some(y)) => Some(x.intersect(&y)),
        (x, None) | (None, x) => x,
    };
    if types.as_ref().is_some_and(TypeSet::is_empty) {
        return never();
    }

    // Rows `const`, `enum`, the limits, the annotations and every other keyword.
    let mut keywords = a.keywords.clone();
    let mut conflicts: Vec<(String, Value, Value)> = Vec::new();
    for (k, vb) in &b.keywords {
        let Some(va) = keywords.get(k) else {
            keywords.insert(k.clone(), vb.clone());
            continue;
        };
        if json_eq(va, vb) || ANNOTATIONS.contains(&k.as_str()) {
            continue;
        }
        let va = va.clone();
        match k.as_str() {
            "const" => return never(),
            "enum" => match (&va, vb) {
                (Value::Array(x), Value::Array(y)) => {
                    let common: Vec<Value> = x
                        .iter()
                        .filter(|v| y.iter().any(|w| json_eq(v, w)))
                        .cloned()
                        .collect();
                    if common.is_empty() {
                        return never();
                    }
                    keywords.insert(k.clone(), Value::Array(common));
                }
                _ => conflicts.push((k.clone(), va, vb.clone())),
            },
            "minLength" | "minItems" | "maxLength" => match (va.as_f64(), vb.as_f64()) {
                (Some(x), Some(y)) => {
                    let take_b = if k == "maxLength" { y < x } else { y > x };
                    if take_b {
                        keywords.insert(k.clone(), vb.clone());
                    }
                }
                _ => conflicts.push((k.clone(), va, vb.clone())),
            },
            _ => conflicts.push((k.clone(), va, vb.clone())),
        }
    }
    for (k, _, _) in &conflicts {
        keywords.remove(k);
    }
    // Row `const` and `enum`.
    if let (Some(c), Some(Value::Array(e))) = (keywords.get("const"), keywords.get("enum")) {
        if !e.iter().any(|v| json_eq(v, c)) {
            return never();
        }
        keywords.remove("enum");
    }

    // Rows `properties` and `additionalProperties`.
    let allowed = |n: &Node| {
        n.closed.then(|| {
            n.properties
                .iter()
                .flat_map(Properties::keys)
                .cloned()
                .collect::<BTreeSet<_>>()
        })
    };
    let (allowed_a, allowed_b) = (allowed(&a), allowed(&b));
    let mut forbidden: BTreeSet<String> = a.forbidden.union(&b.forbidden).cloned().collect();
    let properties = if a.properties.is_none() && b.properties.is_none() {
        None
    } else {
        let mut pa = a.properties.unwrap_or_default();
        let mut pb = b.properties.unwrap_or_default();
        // The order of `a`, then each new name of `b` in its order.
        let mut names: Vec<String> = pa.keys().cloned().collect();
        names.extend(pb.keys().filter(|k| !pa.contains_key(*k)).cloned());
        let mut out = Properties::new();
        for name in names {
            let allows =
                |s: &Option<BTreeSet<String>>| s.as_ref().is_none_or(|s| s.contains(&name));
            if forbidden.contains(&name) || !allows(&allowed_a) || !allows(&allowed_b) {
                forbidden.insert(name);
                continue;
            }
            let p = match (pa.swap_remove(&name), pb.swap_remove(&name)) {
                (Some(x), Some(y)) => combine(x, y, true, start, defs, budget)?,
                (Some(x), None) | (None, Some(x)) => x,
                (None, None) => unreachable!("the name comes from one of the two maps"),
            };
            out.insert(name, p);
        }
        Some(out)
    };

    // Row `required`.
    let required = match (a.required, b.required) {
        (Some(x), Some(y)) => Some(x.union(&y).cloned().collect()),
        (x, None) | (None, x) => x,
    };

    // Row `items`.
    let items = match (a.items, b.items) {
        (Some(x), Some(y)) => Some(Box::new(combine(*x, *y, true, start, defs, budget)?)),
        (x, None) | (None, x) => x,
    };

    let mut all_of = a.all_of;
    all_of.extend(b.all_of);
    let mut any_of = a.any_of;
    any_of.extend(b.any_of);

    // Row `pattern`, `format`: they do not apply without `string`.
    if types
        .as_ref()
        .is_some_and(|t| !t.contains(JsonType::String))
    {
        conflicts.retain(|(k, _, _)| k != "pattern" && k != "format");
        all_of.retain(|m| !is_string_only_member(m));
    }

    let mut r = Node {
        mark: Mark::Schema,
        origin: a.origin.clone(),
        types,
        properties,
        required,
        closed: a.closed || b.closed,
        unevaluated_closed: a.unevaluated_closed || b.unevaluated_closed,
        forbidden,
        items,
        all_of,
        any_of,
        reference: None,
        keywords,
    };

    // Rows `pattern`, `format` and "any other keyword": a leaf `allOf`, or the error.
    if !conflicts.is_empty() || !r.all_of.is_empty() {
        let leaf = Node {
            all_of: Vec::new(),
            ..r.clone()
        };
        if !leaf.is_leaf() || !r.all_of.iter().all(Node::is_leaf) {
            return Err(UnsupportedSchema::new("allOf", start, REMEDY_COMPOSITION));
        }
    }
    for (k, va, vb) in conflicts {
        for v in [va, vb] {
            budget.add(1)?;
            let mut member = Node::any(&r.origin);
            member.mark = Mark::Schema;
            member.keywords.insert(k.clone(), v);
            r.all_of.push(member);
        }
    }
    Ok(r)
}

/// Replace a plain-ref node with a copy of its target, until it is not a ref.
fn inline(n: Node, defs: &mut Defs<'_>, budget: &mut Budget) -> Result<Node, UnsupportedSchema> {
    let mut n = n;
    while let Some(r) = n.reference.take() {
        n = defs.expand(&r, budget)?;
    }
    Ok(n)
}

/// Close a member whose `unevaluatedProperties: false` can see only its own properties.
///
/// The flag of a member sees only the member's own subtree, so the closed member is exact and the
/// flag is cleared. A later merge with an `anyOf` of another member is then not an error. The
/// error stays for a flag beside an `anyOf` in the same member.
fn seal(n: Node, start: &str) -> Result<Node, UnsupportedSchema> {
    let mut n = n;
    if n.mark == Mark::Schema && n.unevaluated_closed {
        if !n.any_of.is_empty() {
            // A defensive check: in `transform`, step 5 normalizes each member first, so the flag
            // is never beside an `anyOf` here. The step-3-only path (`upto(_, 2)`) still gets to
            // this check. Keep the keyword `unevaluatedProperties`: it is a user error, not `internal`.
            return Err(UnsupportedSchema::new(
                "unevaluatedProperties",
                start,
                REMEDY_STRUCT,
            ));
        }
        n.closed = true;
        n.unevaluated_closed = false;
    }
    Ok(n)
}

/// `a` with each annotation of `b` that `a` does not have.
fn add_annotations(a: Node, b: &Node) -> Node {
    let mut a = a;
    for (k, v) in &b.keywords {
        if ANNOTATIONS.contains(&k.as_str()) && !a.keywords.contains_key(k) {
            a.keywords.insert(k.clone(), v.clone());
        }
    }
    a
}

/// Return `true` for an `allOf` member that holds only `pattern` and `format`.
fn is_string_only_member(m: &Node) -> bool {
    let mut rest = m.clone();
    rest.keywords.retain(|k, _| k != "pattern" && k != "format");
    m.mark == Mark::Schema
        && rest.keywords.len() < m.keywords.len()
        && !rest.has_value_keywords()
        && rest.any_of.is_empty()
}

/// JSON equality: numbers compare by value, so `1` equals `1.0`.
fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(i), Some(j)) => i == j,
            _ => match (x.as_u64(), y.as_u64()) {
                (Some(i), Some(j)) => i == j,
                _ => x.as_f64() == y.as_f64(),
            },
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| json_eq(v, w))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| json_eq(v, w)))
        }
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::native_schema::error::{Budget, MAX_CREATED_NODES};
    use crate::translate::native_schema::node::{parse, to_value};
    use crate::translate::native_schema::pipeline::upto;
    use crate::translate::native_schema::refs::Defs;
    use serde_json::{json, Value};
    use std::collections::BTreeSet;

    fn m(s: Value) -> Result<Value, (&'static str, String)> {
        let root = parse(&s, &s, "#", false).unwrap();
        merge_all_of(root, &mut Defs::new(&s, false), &mut Budget::new())
            .map(|n| to_value(&n))
            .map_err(|e| (e.keyword, e.pointer))
    }

    #[test]
    fn merge_type_number_and_integer_gives_integer() {
        // challenge (a)
        assert_eq!(
            m(json!({"allOf":[{"type":"number"},{"type":"integer"}]})).unwrap(),
            json!({"type":"integer"})
        );
    }
    #[test]
    fn merge_disjoint_types_give_never() {
        assert_eq!(
            m(json!({"allOf":[{"type":"string"},{"type":"integer"}]})).unwrap(),
            json!(false)
        );
    }
    #[test]
    fn merge_any_member_is_identity_and_own_annotation_wins() {
        assert_eq!(
            m(json!({"description":"own","allOf":[{"description":"m","type":"string"},{}]}))
                .unwrap(),
            json!({"description":"own","type":"string"})
        );
    }
    #[test]
    fn merge_first_member_annotation_wins_without_own() {
        assert_eq!(
            m(json!({"allOf":[{"title":"a","type":"string"},{"title":"b"}]})).unwrap(),
            json!({"title":"a","type":"string"})
        );
    }
    #[test]
    fn merge_never_member_gives_never() {
        assert_eq!(
            m(json!({"allOf":[{"type":"string"},false]})).unwrap(),
            json!(false)
        );
    }
    #[test]
    fn merge_properties_union_and_recursive() {
        assert_eq!(
            m(json!({"allOf":[{"properties":{"a":{"type":"string"}}},{"properties":{"a":{"minLength":2},"b":{"type":"integer"}}}]})).unwrap(),
            json!({"properties":{"a":{"type":"string","minLength":2},"b":{"type":"integer"}}})
        );
    }
    #[test]
    fn merge_closed_side_removes_other_names() {
        let v = m(json!({"allOf":[{"properties":{"a":{"type":"string"}},"additionalProperties":false},{"properties":{"b":{"type":"string"}}}]})).unwrap();
        assert_eq!(
            v,
            json!({"properties":{"a":{"type":"string"}},"additionalProperties":false})
        );
    }
    #[test]
    fn merge_both_closed_allows_the_intersection() {
        let v = m(json!({"allOf":[{"properties":{"a":{},"b":{}},"additionalProperties":false},{"properties":{"b":{},"c":{}},"additionalProperties":false}]})).unwrap();
        assert_eq!(
            v["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["b"]
        );
    }
    #[test]
    fn merge_required_is_the_union() {
        let v = m(json!({"allOf":[{"required":["a"]},{"required":["b"]}]})).unwrap();
        assert_eq!(v["required"], json!(["a", "b"]));
    }
    #[test]
    fn merge_unevaluated_flag_is_or() {
        // The flag of the node itself sees its `allOf` members: it stays on the merged node.
        let v = m(json!({"unevaluatedProperties":false,"allOf":[{"type":"object"}]})).unwrap();
        assert_eq!(v["unevaluatedProperties"], json!(false));
        // The flag of a member sees only that member: the member is closed, and the flag is gone.
        let v = m(json!({"allOf":[{"type":"object"},{"unevaluatedProperties":false}]})).unwrap();
        assert_eq!(v.get("unevaluatedProperties"), None, "{v}");
        assert_eq!(v["additionalProperties"], json!(false), "{v}");
    }
    #[test]
    fn merge_array_items_are_merged() {
        // challenge (c)
        let v = m(json!({"allOf":[
            {"properties":{"l":{"type":"array","items":{"type":"object","properties":{"a":{"type":"string"}}}}}},
            {"properties":{"l":{"type":"array","items":{"properties":{"b":{"type":"integer"}}},"minItems":1}}}]})).unwrap();
        assert_eq!(
            v["properties"]["l"],
            json!({"type":"array","minItems":1,"items":{"type":"object","properties":{"a":{"type":"string"},"b":{"type":"integer"}}}})
        );
    }
    #[test]
    fn merge_two_any_of_sources_stay_apart() {
        // challenge (d)
        let s = json!({"allOf":[{"anyOf":[{"const":1},{"const":2}]},{"anyOf":[{"const":3},{"const":4}]}]});
        let root = parse(&s, &s, "#", false).unwrap();
        let n = merge_all_of(root, &mut Defs::new(&s, false), &mut Budget::new()).unwrap();
        assert_eq!(n.any_of.len(), 2);
    }
    #[test]
    fn merge_const_and_enum_rows() {
        assert_eq!(
            m(json!({"allOf":[{"const":"a"},{"const":"a"}]})).unwrap(),
            json!({"const":"a"})
        );
        assert_eq!(
            m(json!({"allOf":[{"const":"a"},{"const":"b"}]})).unwrap(),
            json!(false)
        );
        assert_eq!(
            m(json!({"allOf":[{"enum":["a","b"]},{"enum":["b","c"]}]})).unwrap(),
            json!({"enum":["b"]})
        );
        assert_eq!(
            m(json!({"allOf":[{"enum":["a"]},{"enum":["c"]}]})).unwrap(),
            json!(false)
        );
        assert_eq!(
            m(json!({"allOf":[{"const":"b"},{"enum":["a","b"]}]})).unwrap(),
            json!({"const":"b"})
        );
        assert_eq!(
            m(json!({"allOf":[{"const":"z"},{"enum":["a","b"]}]})).unwrap(),
            json!(false)
        );
    }
    #[test]
    fn merge_length_limits() {
        assert_eq!(
            m(json!({"allOf":[{"minLength":1,"maxLength":9,"minItems":0},{"minLength":3,"maxLength":5,"minItems":1}]})).unwrap(),
            json!({"minLength":3,"maxLength":5,"minItems":1})
        );
    }
    #[test]
    fn merge_different_patterns_on_a_leaf_give_a_leaf_all_of() {
        // R2.1 case 52
        assert_eq!(
            m(json!({"allOf":[{"type":"string","pattern":"^a"},{"pattern":"b$"}]})).unwrap(),
            json!({"type":"string","allOf":[{"pattern":"^a"},{"pattern":"b$"}]})
        );
    }
    #[test]
    fn merge_format_without_string_type_is_removed() {
        assert_eq!(
            m(json!({"allOf":[{"type":"integer","format":"int32"},{"format":"int64"}]})).unwrap(),
            json!({"type":"integer"})
        );
    }
    #[test]
    fn merge_different_patterns_on_an_object_node_give_all_of_error() {
        assert_eq!(
            m(json!({"allOf":[{"type":["object","string"],"properties":{"a":{"type":"string"}},"pattern":"^a"},{"pattern":"b"}]})).unwrap_err(),
            ("allOf", "#".into())
        );
    }
    #[test]
    fn merge_other_keyword_conflict_on_a_leaf_gives_all_of() {
        assert_eq!(
            m(json!({"allOf":[{"type":"string","x-k":1},{"x-k":2}]})).unwrap(),
            json!({"type":"string","allOf":[{"x-k":1},{"x-k":2}]})
        );
    }
    #[test]
    fn merge_object_with_leaf_gives_one_node() {
        // challenge (b)
        assert_eq!(
            m(json!({"allOf":[{"type":"object","properties":{"a":{"type":"string"}}},{"type":["object","null"]}]})).unwrap(),
            json!({"type":"object","properties":{"a":{"type":"string"}}})
        );
    }
    #[test]
    fn ref_member_is_inlined_and_merge_only_entry_is_removed() {
        // R2.1 case 14
        let v = upto(
            &json!({"type":"object","allOf":[{"$ref":"#/$defs/A"},{"properties":{"t":{"const":"x"}}}],
            "$defs":{"A":{"properties":{"x":{"type":"string"}}}}}),
            2,
        )
        .unwrap()
        .0;
        assert_eq!(
            v["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["t", "x"]
        );
        assert!(v.get("$defs").is_none() && v.get("allOf").is_none());
    }
    #[test]
    fn ref_composition_is_inlined_and_the_field_description_wins() {
        let v = upto(
            &json!({"type":"object","properties":{"m":{"$ref":"#/$defs/Money","description":"field"}},
            "$defs":{"Money":{"description":"struct","type":"object","properties":{"c":{"type":"string"}}}}}),
            2,
        )
        .unwrap()
        .0;
        assert_eq!(
            v["properties"]["m"],
            json!({"description":"field","type":"object","properties":{"c":{"type":"string"}}})
        );
    }
    #[test]
    fn def_used_plain_and_merged_is_kept_once_and_inlined_once() {
        // Review Focus 2
        let v = upto(
            &json!({"type":"object","properties":{
            "a":{"$ref":"#/$defs/M"},
            "b":{"$ref":"#/$defs/M","properties":{"extra":{"type":"string"}}}},
            "$defs":{"M":{"type":"object","properties":{"x":{"type":"string"}}}}}),
            2,
        )
        .unwrap()
        .0;
        assert_eq!(v["properties"]["a"], json!({"$ref":"#/$defs/M"}));
        assert_eq!(
            v["properties"]["b"]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["extra", "x"]
        );
        assert_eq!(v["$defs"].as_object().unwrap().len(), 1);
    }
    #[test]
    fn cases_06_and_07_record_forbidden_names() {
        let s = json!({"type":"object","additionalProperties":false,"allOf":[{"properties":{"a":{"type":"string"}},"required":["a"]},{"properties":{"b":{"type":"string"}},"required":["b"]}]});
        let n = merge_all_of(
            parse(&s, &s, "#", false).unwrap(),
            &mut Defs::new(&s, false),
            &mut Budget::new(),
        )
        .unwrap();
        assert_eq!(
            n.forbidden,
            BTreeSet::from(["a".to_owned(), "b".to_owned()])
        );
    }
    #[test]
    fn merge_counts_against_the_budget() {
        let s = json!({"allOf":[{"type":"string"},{"minLength":1}]});
        let mut b = Budget::new();
        b.add(MAX_CREATED_NODES).unwrap();
        let e = merge_all_of(
            parse(&s, &s, "#", false).unwrap(),
            &mut Defs::new(&s, false),
            &mut b,
        )
        .unwrap_err();
        assert_eq!((e.keyword, e.pointer.as_str()), ("size", "#"));
    }

    // Tests added beyond the brief.

    #[test]
    fn merge_case_06_closed_members_forbid_each_other() {
        // R2.1 case 06: each closed member forbids the name of the other member.
        let s = json!({"allOf":[
            {"type":"object","properties":{"a":{"type":"string"}},"required":["a"],"additionalProperties":false},
            {"type":"object","properties":{"b":{"type":"string"}},"required":["b"],"additionalProperties":false}]});
        let n = merge_all_of(
            parse(&s, &s, "#", false).unwrap(),
            &mut Defs::new(&s, false),
            &mut Budget::new(),
        )
        .unwrap();
        assert_eq!(
            n.forbidden,
            BTreeSet::from(["a".to_owned(), "b".to_owned()])
        );
        assert_eq!(
            to_value(&n),
            json!({"type":"object","properties":{},"required":["a","b"],"additionalProperties":false})
        );
    }
    #[test]
    fn merge_member_unevaluated_flag_sees_only_its_own_properties() {
        // Under JSON Schema the member `unevaluatedProperties: false` does not see the
        // `properties` of the node itself, so the object must not have `a`.
        let s =
            json!({"properties":{"a":{"type":"string"}},"allOf":[{"unevaluatedProperties":false}]});
        let n = merge_all_of(
            parse(&s, &s, "#", false).unwrap(),
            &mut Defs::new(&s, false),
            &mut Budget::new(),
        )
        .unwrap();
        assert!(n.closed);
        assert_eq!(n.forbidden, BTreeSet::from(["a".to_owned()]));
        assert_eq!(n.properties.unwrap().len(), 0);
    }
    #[test]
    fn merge_own_unevaluated_flag_sees_the_member_properties() {
        let v = m(
            json!({"unevaluatedProperties":false,"allOf":[{"properties":{"a":{"type":"string"}}}]}),
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"properties":{"a":{"type":"string"}},"unevaluatedProperties":false})
        );
    }
    #[test]
    fn merge_member_unevaluated_flag_beside_any_of_gives_the_error() {
        let e = m(json!({"properties":{"a":{"type":"string"}},
            "allOf":[{"unevaluatedProperties":false,"anyOf":[{"properties":{"b":{"type":"string"}}}]}]}))
        .unwrap_err();
        assert_eq!(e, ("unevaluatedProperties", "#".into()));
    }
    #[test]
    fn merge_removed_name_is_not_merged() {
        // `b` is forbidden by the closed member, so its conflicting object schemas never merge.
        let v = m(json!({"allOf":[
            {"properties":{"a":{"type":"string"}},"additionalProperties":false},
            {"properties":{"b":{"type":"object","properties":{},"pattern":"x"}}},
            {"properties":{"b":{"pattern":"y"}}}]}))
        .unwrap();
        assert_eq!(
            v,
            json!({"properties":{"a":{"type":"string"}},"additionalProperties":false})
        );
    }
    #[test]
    fn merge_leaf_pattern_members_are_removed_when_string_goes_away() {
        let v = m(json!({"allOf":[{"pattern":"^a"},{"pattern":"b$"},{"type":"object","properties":{"p":{"type":"string"}}}]})).unwrap();
        assert_eq!(
            v,
            json!({"type":"object","properties":{"p":{"type":"string"}}})
        );
    }
    #[test]
    fn merge_leaf_all_of_on_a_node_that_becomes_an_object_gives_all_of_error() {
        let e = m(json!({"allOf":[{"x-k":1},{"x-k":2},{"type":"object","properties":{"p":{}}}]}))
            .unwrap_err();
        assert_eq!(e, ("allOf", "#".into()));
    }
    #[test]
    fn merge_a_third_pattern_stays_on_the_node() {
        assert_eq!(
            m(json!({"allOf":[{"pattern":"a"},{"pattern":"b"},{"pattern":"c"}]})).unwrap(),
            json!({"pattern":"c","allOf":[{"pattern":"a"},{"pattern":"b"}]})
        );
    }
    #[test]
    fn merge_enum_uses_json_number_equality() {
        assert_eq!(
            m(json!({"allOf":[{"enum":[1,2]},{"enum":[1.0,3]}]})).unwrap(),
            json!({"enum":[1]})
        );
        assert_eq!(
            m(json!({"allOf":[{"const":2},{"const":2.0}]})).unwrap(),
            json!({"const":2})
        );
    }
    #[test]
    fn merge_items_on_one_side_is_kept() {
        assert_eq!(
            m(json!({"allOf":[{"type":"array"},{"items":{"type":"string"}}]})).unwrap(),
            json!({"type":"array","items":{"type":"string"}})
        );
    }
    #[test]
    fn merge_any_of_sources_are_joined_in_order() {
        let v = m(json!({"anyOf":[{"const":0}],"allOf":[{"anyOf":[{"const":1}]}]})).unwrap();
        assert_eq!(
            v,
            json!({"anyOf":[{"const":0}],"allOf":[{"anyOf":[{"const":1}]}]})
        );
    }
    #[test]
    fn merge_nested_all_of_is_merged_bottom_up() {
        assert_eq!(
            m(json!({"properties":{"p":{"allOf":[{"type":"string"},{"minLength":1}]}}})).unwrap(),
            json!({"properties":{"p":{"type":"string","minLength":1}}})
        );
    }
    #[test]
    fn merge_property_refs_on_both_sides_are_inlined() {
        let v = upto(
            &json!({"type":"object","allOf":[
                {"properties":{"a":{"$ref":"#/$defs/A"}}},
                {"properties":{"a":{"description":"d"}}}],
                "$defs":{"A":{"type":"string"}}}),
            2,
        )
        .unwrap()
        .0;
        assert_eq!(
            v,
            json!({"type":"object","properties":{"a":{"type":"string","description":"d"}}})
        );
    }
    #[test]
    fn merge_ref_target_with_its_own_all_of_is_merged_first() {
        let v = upto(
            &json!({"type":"object","allOf":[{"$ref":"#/$defs/A"}],
                "$defs":{"A":{"allOf":[{"properties":{"x":{"type":"string"}}},{"required":["x"]}]}}}),
            2,
        )
        .unwrap()
        .0;
        assert_eq!(
            v,
            json!({"type":"object","properties":{"x":{"type":"string"}},"required":["x"]})
        );
    }
    #[test]
    fn kept_entry_with_all_of_is_merged() {
        let v = upto(
            &json!({"type":"object","properties":{"a":{"$ref":"#/$defs/A"}},
                "$defs":{"A":{"allOf":[{"type":"object"},{"properties":{"x":{"type":"string"}}}]}}}),
            2,
        )
        .unwrap()
        .0;
        assert_eq!(
            v["$defs"]["A"],
            json!({"type":"object","properties":{"x":{"type":"string"}}})
        );
    }
}
