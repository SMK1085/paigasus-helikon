//! Step 5 of the closed-schema transform (R2.4 step 5), and the fixpoint of steps 3 and 5.
//!
//! [`normalize`] works bottom-up. At each node it merges `allOf` (step 3, with [`merge`]), and
//! then it distributes a flattened node (step 5). A flattened node has one or more `anyOf`
//! sources beside a value keyword, or more than one source. Distribution replaces the sources
//! with one `anyOf` whose branches are `M(P, B1, B2, ...)`, one for each combination of one branch
//! from each source. `P` is the node without its sources and its annotations. The annotations stay
//! on the `anyOf` node.
//!
//! A merge can make a node that is not normal again: the merge of two property schemas, one with
//! `anyOf`, is a flattened node. Each merge result and each branch result is therefore normalized
//! again, until no node has a non-leaf `allOf` and no node has a source beside a value keyword.
//! The runaway guard makes sure that the repetition ends.
//!
//! Rules that the R2.4 text does not state:
//!
//! - A node with more than one source is distributed also when it has no value keyword. A JSON
//!   object holds one `anyOf`, so the other sources would be `allOf` members beside it.
//! - A branch result that is a nested `anyOf` whose branches are all removed accepts no value. In
//!   a branch, it is removed like any other `Never` result. In other places it gives the error
//!   `anyOf`.
//! - A `$ref` branch is inlined before the product, so a target that accepts any value is the
//!   identity too. A removed `$ref` branch is reported by its branch pointer.
//! - An `anyOf` with an `Any` branch accepts every value, so the node is read as `Any` (it keeps
//!   its annotations). The position rules for `Any` then apply (spec R2.5): the identity in an
//!   `allOf` member and in a distributed branch. Step 8 gives the `schema` error at the root, at a
//!   property value and at `items`.
//! - `unevaluatedProperties: false` sees the properties of every `anyOf` branch that validates.
//!   When the flag meets a source whose branches can overlap (an input `anyOf` with two or more
//!   `Schema` branches), the distribution would be stricter than the input, so it gives the error
//!   `unevaluatedProperties`. A renamed `oneOf` has exclusive branches, and an `Any` branch adds no
//!   property, so both are exact. The `anyOf` that a distribution makes keeps the keyword
//!   `oneOf` when every source of the product was exclusive in this sense, else `anyOf`.
//! - The report has each pointer one time, and no pointer inside a branch that was removed as a
//!   whole.

use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use super::error::{Budget, UnsupportedSchema, REMEDY_COMPOSITION, REMEDY_SIZE, REMEDY_STRUCT};
use super::merge::merge;
use super::node::{Mark, Node, Source, ANNOTATIONS};
use super::pipeline::Report;
use super::refs::Defs;

/// Steps 3 and 5 on the subtree of `n`, to a fixpoint. Push the pointer of each removed branch
/// into `report.removed_branches`.
///
/// # Errors
///
/// Gives `anyOf` when distribution removes every branch, `unevaluatedProperties` when the flag
/// meets an `anyOf` whose branches can overlap, `size` when the runaway guard stops, and the
/// errors of [`merge`].
pub(super) fn normalize(
    n: Node,
    defs: &mut Defs<'_>,
    budget: &mut Budget,
    report: &mut Report,
) -> Result<Node, UnsupportedSchema> {
    let n = walk(n, false, defs, budget, report)?;
    tidy(&mut report.removed_branches);
    Ok(n)
}

/// Remove the repeated pointers, and each pointer inside a branch that was removed as a whole.
fn tidy(list: &mut Vec<String>) {
    let whole: Vec<String> = list
        .iter()
        .filter(|p| !p.contains(" + "))
        .map(|p| format!("{p}/"))
        .collect();
    let mut seen = BTreeSet::new();
    list.retain(|p| {
        let inside = p
            .split(" + ")
            .any(|c| whole.iter().any(|w| c.starts_with(w.as_str())));
        !inside && seen.insert(p.clone())
    });
}

/// Normalize `n`. `in_branch` is `true` for an `anyOf` branch: there, a node whose branches are
/// all removed becomes `Never` and gives no error.
fn walk(
    n: Node,
    in_branch: bool,
    defs: &mut Defs<'_>,
    budget: &mut Budget,
    report: &mut Report,
) -> Result<Node, UnsupportedSchema> {
    let n = children(n, defs, budget, report)?;
    settle(n, in_branch, defs, budget, report)
}

/// Normalize the children of `n`: the property values, `items`, the `allOf` members and the
/// `anyOf` branches.
fn children(
    n: Node,
    defs: &mut Defs<'_>,
    budget: &mut Budget,
    report: &mut Report,
) -> Result<Node, UnsupportedSchema> {
    let mut n = n;
    if let Some(props) = n.properties.take() {
        let mut out = BTreeMap::new();
        for (name, p) in props {
            out.insert(name, walk(p, false, defs, budget, report)?);
        }
        n.properties = Some(out);
    }
    if let Some(items) = n.items.take() {
        n.items = Some(Box::new(walk(*items, false, defs, budget, report)?));
    }
    for m in mem::take(&mut n.all_of) {
        let m = walk(m, false, defs, budget, report)?;
        n.all_of.push(m);
    }
    for source in &mut n.any_of {
        for b in mem::take(&mut source.branches) {
            let b = walk(b, true, defs, budget, report)?;
            source.branches.push(b);
        }
    }
    Ok(n)
}

/// Steps 3 and 5 on `n`, whose children are normal.
fn settle(
    n: Node,
    in_branch: bool,
    defs: &mut Defs<'_>,
    budget: &mut Budget,
    report: &mut Report,
) -> Result<Node, UnsupportedSchema> {
    let mut n = n;
    if !n.all_of.is_empty() {
        n = fold(n, defs, budget)?;
        // A merge of two property (or `items`) schemas is not normal yet.
        n = children(n, defs, budget, report)?;
    }
    if n.mark != Mark::Schema || n.any_of.is_empty() {
        return Ok(n);
    }
    if n.has_value_keywords() || n.any_of.len() > 1 {
        return distribute(n, in_branch, defs, budget, report);
    }
    // One source and only annotations: the node stays an `anyOf`. With an `Any` branch it
    // accepts every value.
    if n.any_of[0].branches.iter().any(|b| b.mark == Mark::Any) {
        return Ok(any_with(&n.origin, n.keywords));
    }
    Ok(n)
}

/// An `Any` node with the annotations `keywords`.
fn any_with(origin: &str, keywords: BTreeMap<String, serde_json::Value>) -> Node {
    let mut a = Node::any(origin);
    a.keywords = keywords;
    a
}

/// Step 3 at one node: fold the own keywords of `n` and then each `allOf` member, in input order.
fn fold(n: Node, defs: &mut Defs<'_>, budget: &mut Budget) -> Result<Node, UnsupportedSchema> {
    let mut n = n;
    let members = mem::take(&mut n.all_of);
    if n.mark == Mark::Schema && n.only_annotations() {
        n.mark = Mark::Any;
    }
    let start = n.origin.clone();
    let mut acc = n;
    for m in members {
        acc = merge(acc, m, &start, defs, budget)?;
    }
    Ok(acc)
}

/// Step 5 at one flattened node `n`.
fn distribute(
    n: Node,
    in_branch: bool,
    defs: &mut Defs<'_>,
    budget: &mut Budget,
    report: &mut Report,
) -> Result<Node, UnsupportedSchema> {
    let mut p = n;
    let origin = p.origin.clone();
    let mut sources = mem::take(&mut p.any_of);
    let annotations: BTreeMap<String, serde_json::Value> = p
        .keywords
        .iter()
        .filter(|(k, _)| ANNOTATIONS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    p.keywords.retain(|k, _| !ANNOTATIONS.contains(&k.as_str()));
    if p.only_annotations() {
        p.mark = Mark::Any;
    }

    // The runaway guard, before any merge.
    let product = sources
        .iter()
        .try_fold(1usize, |acc, s| acc.checked_mul(s.branches.len()));
    if product.is_none_or(|k| k > budget.remaining()) {
        return Err(UnsupportedSchema::new("size", "", REMEDY_SIZE));
    }

    // A `$ref` branch is a branch that the merge reaches: inline it. Its pointer stays the
    // branch pointer.
    let origins: Vec<Vec<String>> = sources
        .iter()
        .map(|s| s.branches.iter().map(|b| b.origin.clone()).collect())
        .collect();
    for b in sources.iter_mut().flat_map(|s| &mut s.branches) {
        while let Some(r) = b.reference.take() {
            *b = defs.expand(&r, budget)?;
        }
    }

    // `unevaluatedProperties: false` beside branches that can overlap.
    let overlapping = |s: &Source| {
        s.keyword == "anyOf" && s.branches.iter().filter(|b| b.mark == Mark::Schema).count() > 1
    };
    if p.unevaluated_closed && sources.iter().any(overlapping) {
        return Err(UnsupportedSchema::new(
            "unevaluatedProperties",
            &origin,
            REMEDY_STRUCT,
        ));
    }
    let keyword = if sources.iter().any(overlapping) {
        "anyOf"
    } else {
        "oneOf"
    };

    let mut kept = Vec::new();
    let mut found = Vec::new();
    let mut index = vec![0usize; sources.len()];
    'product: loop {
        budget.add(p.count())?;
        let mut r = p.clone();
        let mut pointers = Vec::with_capacity(sources.len());
        for (k, (s, &i)) in sources.iter().zip(&index).enumerate() {
            let b = &s.branches[i];
            pointers.push(origins[k][i].as_str());
            // An `Any` branch is the identity.
            if b.mark != Mark::Any && r.mark != Mark::Never {
                r = merge(r, b.clone(), &origin, defs, budget)?;
            }
        }
        if r.mark != Mark::Never {
            let mut inner = Report::default();
            r = walk(r, true, defs, budget, &mut inner)?;
            if r.mark != Mark::Never {
                found.extend(inner.removed_branches);
            }
        }
        match r.mark {
            Mark::Never => found.push(pointers.join(" + ")),
            // Only when `P` is `Any`: the node accepts every value.
            Mark::Any => return Ok(any_with(&origin, annotations)),
            Mark::Schema => kept.push(r),
        }
        // The next combination: the last source changes first.
        let mut j = index.len();
        loop {
            if j == 0 {
                break 'product;
            }
            j -= 1;
            index[j] += 1;
            if index[j] < sources[j].branches.len() {
                break;
            }
            index[j] = 0;
        }
    }

    if kept.is_empty() {
        if in_branch {
            return Ok(Node::never(&origin));
        }
        return Err(UnsupportedSchema::new("anyOf", &origin, REMEDY_COMPOSITION));
    }
    report.removed_branches.extend(found);
    let mut out = Node::any(&origin);
    out.mark = Mark::Schema;
    out.keywords = annotations;
    out.any_of = vec![Source {
        keyword,
        branches: kept,
    }];
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::native_schema::error::MAX_CREATED_NODES;
    use crate::translate::native_schema::pipeline::upto;
    use serde_json::{json, Value};

    fn n5(s: Value) -> Result<(Value, Vec<String>), (&'static str, String)> {
        upto(&s, 5)
            .map(|(v, r)| (v, r.removed_branches))
            .map_err(|e| (e.keyword, e.pointer))
    }

    fn flat(branches: Value) -> Value {
        json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"oneOf":branches})
    }
    #[test]
    fn open_schemars_case_08_is_distributed() {
        let (v, _) = n5(flat(json!([
        {"properties":{"type":{"type":"string","const":"A"},"x":{"type":"string"}},"required":["type","x"]},
        {"properties":{"type":{"type":"string","const":"B"},"y":{"type":"number"}},"required":["type","y"]}])))
        .unwrap();
        assert_eq!(
            v["anyOf"][0]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["id", "type", "x"]
        );
        assert_eq!(v["anyOf"][1]["required"], json!(["id", "type", "y"]));
        assert!(v.get("properties").is_none() && v.get("required").is_none());
    }
    #[test]
    fn product_of_two_sources_keeps_input_order() {
        let (v, _) = n5(json!({"type":"object","allOf":[
        {"anyOf":[{"properties":{"a":{"const":1}}},{"properties":{"a":{"const":2}}}]},
        {"anyOf":[{"properties":{"b":{"const":1}}},{"properties":{"b":{"const":2}}}]}]}))
        .unwrap();
        let pairs: Vec<(Value, Value)> = (0..4)
            .map(|i| {
                (
                    v["anyOf"][i]["properties"]["a"]["const"].clone(),
                    v["anyOf"][i]["properties"]["b"]["const"].clone(),
                )
            })
            .collect();
        assert_eq!(
            pairs,
            [
                (json!(1), json!(1)),
                (json!(1), json!(2)),
                (json!(2), json!(1)),
                (json!(2), json!(2))
            ]
        );
    }
    #[test]
    fn any_branch_is_the_identity() {
        let (v, _) = n5(
            json!({"type":"object","properties":{"id":{"type":"string"}},"anyOf":[{"properties":{"x":{"type":"string"}}},{}]}),
        )
        .unwrap();
        assert_eq!(
            v["anyOf"][1],
            json!({"type":"object","properties":{"id":{"type":"string"}}})
        );
    }
    #[test]
    fn never_branch_is_removed_and_reported() {
        let (v, removed) = n5(
            json!({"type":"object","oneOf":[{"type":"object","properties":{"a":{"type":"string"}}},{"type":"string"}]}),
        )
        .unwrap();
        assert_eq!(v["anyOf"].as_array().unwrap().len(), 1);
        assert_eq!(removed, ["/oneOf/1"]);
    }
    #[test]
    fn removed_product_branch_reports_joined_pointers() {
        let (_, removed) = n5(json!({"type":"object","allOf":[
        {"anyOf":[{"type":"object"},{"type":"string"}]},{"oneOf":[{"type":"object"},{"type":"integer"}]}]}))
        .unwrap();
        assert_eq!(
            removed,
            [
                "/allOf/0/anyOf/0 + /allOf/1/oneOf/1",
                "/allOf/0/anyOf/1 + /allOf/1/oneOf/0",
                "/allOf/0/anyOf/1 + /allOf/1/oneOf/1"
            ]
        );
    }
    #[test]
    fn all_branches_removed_give_any_of_error() {
        assert_eq!(
            n5(json!({"type":"object","oneOf":[{"type":"string"},{"type":"integer"}]}))
                .unwrap_err(),
            ("anyOf", "#".into())
        );
    }
    #[test]
    fn any_branch_without_value_keywords_reads_as_any() {
        // Controller ruling I2 (spec R2.5): the `anyOf` accepts every value, so it is `Any`.
        // Step 8 (Task 8) gives `schema` for `Any` as a property value; step 5 does not.
        let (v, _) = n5(
            json!({"type":"object","properties":{"v":{"description":"d","anyOf":[{},{"type":"string"}]}}}),
        )
        .unwrap();
        assert_eq!(v["properties"]["v"], json!({"description":"d"}));
    }
    #[test]
    fn any_of_member_with_an_any_branch_is_the_identity() {
        let (v, removed) = n5(
            json!({"type":"object","properties":{"id":{"type":"string"}},
            "allOf":[{"anyOf":[{"properties":{"x":{"type":"string"}}},{}]}]}),
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"type":"object","properties":{"id":{"type":"string"}}})
        );
        assert!(removed.is_empty());
    }
    #[test]
    fn nested_any_of_branch_with_an_any_branch_is_the_identity() {
        let (v, _) = n5(json!({"type":"object","properties":{"id":{"type":"string"}},
            "anyOf":[{"anyOf":[{},{"properties":{"x":{"type":"string"}}}]},{"properties":{"y":{"type":"string"}}}]}))
        .unwrap();
        assert_eq!(
            v,
            json!({"anyOf":[
                {"type":"object","properties":{"id":{"type":"string"}}},
                {"type":"object","properties":{"id":{"type":"string"},"y":{"type":"string"}}}]})
        );
    }
    #[test]
    fn annotations_only_node_is_not_distributed() {
        let (v, _) =
            n5(json!({"description":"d","anyOf":[{"type":"string"},{"type":"null"}]})).unwrap();
        assert_eq!(
            v,
            json!({"description":"d","anyOf":[{"type":"string"},{"type":"null"}]})
        );
    }
    #[test]
    fn fixpoint_distributes_a_merge_result_again() {
        // challenge (e)
        let (v, _) = n5(json!({"type":"object","allOf":[{"properties":{"a":{"type":"string"}}},
        {"anyOf":[{"properties":{"b":{"type":"string"}}},{"properties":{"c":{"type":"string"}}}]}]}))
        .unwrap();
        assert_eq!(
            v["anyOf"][0]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(
            v["anyOf"][1]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["a", "c"]
        );
    }
    #[test]
    fn unevaluated_flag_moves_into_each_branch() {
        // challenge (f)
        let (v, _) = n5(
            json!({"type":"object","properties":{"id":{"type":"string"}},"unevaluatedProperties":false,
        "oneOf":[{"properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]}),
        )
        .unwrap();
        assert!(v.get("unevaluatedProperties").is_none());
        assert_eq!(v["anyOf"][0]["unevaluatedProperties"], json!(false));
        assert_eq!(v["anyOf"][1]["unevaluatedProperties"], json!(false));
    }
    #[test]
    fn flattened_option_enum_any_branch_is_the_identity() {
        let (v, _) = n5(json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],
        "anyOf":[{"oneOf":[{"properties":{"k":{"const":"A"}},"required":["k"]},{"properties":{"k":{"const":"B"}},"required":["k"]}]},{}]}))
        .unwrap();
        assert_eq!(v["anyOf"][0]["anyOf"].as_array().unwrap().len(), 2);
        assert_eq!(
            v["anyOf"][1],
            json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"]})
        );
        // Added: the nested branches hold the parent property too.
        assert_eq!(v["anyOf"][0]["anyOf"][0]["required"], json!(["id", "k"]));
    }
    #[test]
    fn product_guard_stops_a_runaway() {
        let member = json!({"anyOf":(0..8).map(|i| json!({"properties":{format!("p{i}"):{"type":"string"}}})).collect::<Vec<_>>()});
        let s = json!({"type":"object","allOf":vec![member; 6]}); // 8^6 = 262 144 branches
        assert_eq!(n5(s).unwrap_err(), ("size", "#".into()));
    }
    #[test]
    fn ten_thousand_node_schema_passes_the_guard() {
        // Review Focus 4
        let props: serde_json::Map<String, Value> = (0..2000)
            .map(|i| {
                (
                    format!("p{i}"),
                    json!({"type":"object","properties":{
        "a":{"type":"string"},"b":{"type":"integer"},"c":{"type":"boolean"},"d":{"type":"null"}}}),
                )
            })
            .collect();
        assert!(n5(json!({"type":"object","properties":props})).is_ok());
    }

    // Tests added beyond the brief.

    fn eight_branches() -> Value {
        json!({"anyOf":(0..8).map(|i| json!({"properties":{format!("p{i}"):{"type":"string"}}})).collect::<Vec<_>>()})
    }

    #[test]
    fn guard_counts_the_merges_of_a_product_under_the_branch_limit() {
        // 8^5 = 32 768 branches: the product alone is under the guard, its merges are not.
        assert!(8usize.pow(5) < MAX_CREATED_NODES);
        let s = json!({"type":"object","allOf":vec![eight_branches(); 5]});
        assert_eq!(n5(s).unwrap_err(), ("size", "#".into()));
    }
    #[test]
    fn product_guard_stops_before_any_merge() {
        let forty = |k: &str| json!({"anyOf":(0..40).map(|i| json!({"properties":{format!("{k}{i}"):{"type":"string"}}})).collect::<Vec<_>>()});
        let s = json!({"type":"object","allOf":[forty("a"), forty("b")]}); // 1 600 branches
        let root = crate::translate::native_schema::node::parse(&s, &s, "#", false);
        let mut budget = Budget::new();
        budget.add(MAX_CREATED_NODES - 1000).unwrap();
        let e = normalize(
            root,
            &mut Defs::new(&s, false),
            &mut budget,
            &mut Report::default(),
        )
        .unwrap_err();
        assert_eq!(e.keyword, "size");
        // The fold made 2 merges; the product made none.
        assert_eq!(budget.remaining(), 998);
    }
    #[test]
    fn product_of_4096_branches_passes_the_guard() {
        let s = json!({"type":"object","allOf":vec![eight_branches(); 4]});
        let (v, removed) = n5(s).unwrap();
        assert_eq!(v["anyOf"].as_array().unwrap().len(), 4096);
        assert!(removed.is_empty());
    }
    #[test]
    fn nested_branch_with_all_branches_removed_is_removed() {
        let (v, removed) = n5(json!({"type":"object","anyOf":[
            {"anyOf":[{"type":"string"},{"type":"integer"}]},
            {"properties":{"a":{"type":"string"}}}]}))
        .unwrap();
        assert_eq!(
            v,
            json!({"anyOf":[{"type":"object","properties":{"a":{"type":"string"}}}]})
        );
        assert_eq!(removed, ["/anyOf/0"]);
    }
    #[test]
    fn two_sources_without_value_keywords_are_distributed() {
        let (v, _) = n5(json!({"allOf":[
            {"anyOf":[{"type":"object","properties":{"a":{"type":"string"}}},{"type":"object","properties":{"b":{"type":"string"}}}]},
            {"anyOf":[{"type":"object","properties":{"c":{"type":"string"}}},{"type":"object","properties":{"d":{"type":"string"}}}]}]}))
        .unwrap();
        assert!(v.get("allOf").is_none());
        assert_eq!(v["anyOf"].as_array().unwrap().len(), 4);
        assert_eq!(
            v["anyOf"][1]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["a", "d"]
        );
    }
    #[test]
    fn two_sources_with_any_branches_and_no_value_keywords_read_as_any() {
        let (v, _) =
            n5(json!({"allOf":[{"anyOf":[{},{"type":"string"}]},{"anyOf":[{},{"type":"null"}]}]}))
                .unwrap();
        assert_eq!(v, json!({}));
    }
    #[test]
    fn product_with_an_any_combination_reads_as_any() {
        // Two `$ref` branches to an `Any` target: inlined only in step 5.
        let (v, _) = n5(json!({"title":"t","allOf":[
            {"anyOf":[{"$ref":"#/$defs/V"},{"type":"string"}]},
            {"anyOf":[{"$ref":"#/$defs/V"},{"type":"null"}]}],
            "$defs":{"V":{"description":"value"}}}))
        .unwrap();
        assert_eq!(v, json!({"title":"t"}));
    }
    #[test]
    fn unevaluated_flag_beside_an_input_any_of_gives_the_error() {
        // Controller ruling I1: the flag sees every valid `anyOf` branch.
        assert_eq!(
            n5(json!({"type":"object","properties":{"id":{"type":"string"}},"unevaluatedProperties":false,
                "anyOf":[{"properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]}))
            .unwrap_err(),
            ("unevaluatedProperties", "#".into())
        );
    }
    #[test]
    fn unevaluated_flag_beside_a_one_of_is_distributed() {
        let (v, _) = n5(json!({"type":"object","properties":{"id":{"type":"string"}},"unevaluatedProperties":false,
            "oneOf":[{"properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]}))
        .unwrap();
        assert_eq!(v["anyOf"].as_array().unwrap().len(), 2);
    }
    #[test]
    fn unevaluated_flag_beside_an_any_of_with_one_schema_branch_is_distributed() {
        let (v, _) = n5(json!({"type":"object","properties":{"id":{"type":"string"}},"unevaluatedProperties":false,
            "anyOf":[{"properties":{"x":{"type":"string"}}},{}]}))
        .unwrap();
        assert_eq!(v["anyOf"].as_array().unwrap().len(), 2);
    }
    #[test]
    fn unevaluated_flag_meets_a_distributed_member() {
        let member = |kw: &str| {
            json!({"type":"object","properties":{"id":{"type":"string"}},"unevaluatedProperties":false,
                "allOf":[{"type":"object",kw:[{"properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]}]})
        };
        assert_eq!(
            n5(member("anyOf")).unwrap_err(),
            ("unevaluatedProperties", "#".into())
        );
        assert!(n5(member("oneOf")).is_ok());
    }
    #[test]
    fn removed_ref_branch_is_reported_by_its_branch_pointer() {
        let (_, removed) = n5(
            json!({"type":"object","oneOf":[{"$ref":"#/$defs/S"},{"type":"object"}],
            "$defs":{"S":{"type":"string"}}}),
        )
        .unwrap();
        assert_eq!(removed, ["/oneOf/0"]);
    }
    #[test]
    fn report_has_no_pointer_inside_a_removed_branch() {
        let (_, removed) = n5(json!({"type":"string","anyOf":[
            {"type":"object","oneOf":[{"type":"object"},{"type":"integer"}]},{"type":"string"}]}))
        .unwrap();
        assert_eq!(removed, ["/anyOf/0"]);
    }
    #[test]
    fn ref_branch_is_inlined_and_distributed() {
        let (v, _) = n5(
            json!({"type":"object","properties":{"id":{"type":"string"}},
            "oneOf":[{"$ref":"#/$defs/A"}],
            "$defs":{"A":{"type":"object","properties":{"x":{"type":"string"}}}}}),
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"anyOf":[{"type":"object","properties":{"id":{"type":"string"},"x":{"type":"string"}}}]})
        );
    }
    #[test]
    fn removed_branch_inside_a_ref_target_names_the_target_pointer() {
        let (_, removed) = n5(
            json!({"type":"object","properties":{"a":{"$ref":"#/$defs/S"}},
            "$defs":{"S":{"type":"object","oneOf":[{"type":"object"},{"type":"string"}]}}}),
        )
        .unwrap();
        assert_eq!(removed, ["/$defs/S/oneOf/1"]);
    }
    #[test]
    fn annotations_stay_on_the_distributed_node() {
        let (v, _) = n5(json!({"type":"object","description":"d","title":"t",
            "anyOf":[{"properties":{"x":{"type":"string"}}}]}))
        .unwrap();
        assert_eq!(
            v,
            json!({"description":"d","title":"t","anyOf":[{"type":"object","properties":{"x":{"type":"string"}}}]})
        );
    }
    #[test]
    fn merged_property_with_any_of_is_distributed() {
        // The merge of two property schemas, one with `anyOf`, is distributed again.
        let (v, _) = n5(json!({"type":"object","properties":{"p":{"type":"object","properties":{"a":{"type":"string"}}}},
            "allOf":[{"properties":{"p":{"anyOf":[{"properties":{"b":{"type":"string"}}},{"properties":{"c":{"type":"string"}}}]}}}]}))
        .unwrap();
        let p = &v["properties"]["p"];
        assert!(p.get("properties").is_none());
        assert_eq!(
            p["anyOf"][0]["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
    }
    #[test]
    fn transform_is_deterministic() {
        let s = json!({"type":"object","properties":{"id":{"type":"string"}},"allOf":[
            {"anyOf":[{"properties":{"a":{"const":1}}},{"type":"string"}]},
            {"oneOf":[{"properties":{"b":{"const":1}}},{"properties":{"b":{"const":2}}}]}]});
        let a = serde_json::to_vec(&n5(s.clone()).unwrap()).unwrap();
        let b = serde_json::to_vec(&n5(s).unwrap()).unwrap();
        assert_eq!(a, b);
    }

    // The schemars shapes with `unevaluatedProperties: false` beside a flattened enum. The seal
    // of the merge (Task 6) must never give its `unevaluatedProperties` error after step 5.

    fn deny_flatten() -> Value {
        json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],
            "unevaluatedProperties":false,
            "oneOf":[
                {"type":"object","properties":{"kind":{"type":"string","const":"A"},"x":{"type":"string"}},"required":["kind","x"]},
                {"type":"object","properties":{"kind":{"type":"string","const":"B"},"y":{"type":"number"}},"required":["kind","y"]}]})
    }

    #[test]
    fn seal_error_cannot_occur_for_deny_unknown_fields_beside_a_flattened_enum() {
        let mut option = deny_flatten();
        let branches = option.as_object_mut().unwrap().remove("oneOf").unwrap();
        option["anyOf"] = json!([{"oneOf": branches}, {}]);
        let shapes = [
            // At the root.
            deny_flatten(),
            // The flattened `Option<Enum>`.
            option.clone(),
            // A ref composition: a field with a `description`.
            json!({"type":"object","properties":{"f":{"$ref":"#/$defs/S","description":"d"}},
                "$defs":{"S":deny_flatten()}}),
            json!({"type":"object","properties":{"f":{"$ref":"#/$defs/S","description":"d"}},
                "$defs":{"S":option}}),
            // An internally tagged enum variant that wraps the struct.
            json!({"type":"object","properties":{"v":{"oneOf":[
                {"type":"object","properties":{"t":{"type":"string","const":"V"}},"required":["t"],"$ref":"#/$defs/S"}]}},
                "$defs":{"S":deny_flatten()}}),
            // An inline `allOf` member, and a merge of two property schemas.
            json!({"type":"object","allOf":[deny_flatten()]}),
            json!({"type":"object","properties":{"f":{"description":"d"}},"allOf":[{"properties":{"f":deny_flatten()}}]}),
        ];
        for s in shapes {
            let r = n5(s.clone());
            assert!(r.is_ok(), "{s}: {r:?}");
            // The flag stays only inside the branches: no object has it beside `anyOf`.
            let v = r.unwrap().0;
            assert!(!flag_beside_any_of(&v), "{v}");
        }
    }
    fn flag_beside_any_of(v: &Value) -> bool {
        match v {
            Value::Object(m) => {
                (m.contains_key("anyOf") && m.contains_key("unevaluatedProperties"))
                    || m.values().any(flag_beside_any_of)
            }
            Value::Array(a) => a.iter().any(flag_beside_any_of),
            _ => false,
        }
    }
    #[test]
    fn flag_beside_any_of_finds_the_shape() {
        assert!(flag_beside_any_of(
            &json!({"x":[{"anyOf":[],"unevaluatedProperties":false}]})
        ));
        assert!(!flag_beside_any_of(
            &json!({"anyOf":[{"unevaluatedProperties":false}]})
        ));
    }
    #[test]
    fn unevaluated_flag_of_a_ref_target_seals_its_branches_in_the_variant() {
        // Under JSON Schema the flag of `S` does not see the tag `t`, so the variant forbids `t`.
        let (v, _) = n5(
            json!({"type":"object","properties":{"t":{"type":"string","const":"V"}},
            "required":["t"],"$ref":"#/$defs/S","$defs":{"S":deny_flatten()}}),
        )
        .unwrap();
        assert!(v["anyOf"][0]["properties"].get("t").is_none());
        assert_eq!(v["anyOf"][0]["additionalProperties"], json!(false));
    }
    #[test]
    fn normalize_leaves_no_flattened_node() {
        let s = flat(json!([{"properties":{"x":{"type":"string"}}},{}]));
        let root = crate::translate::native_schema::node::parse(&s, &s, "#", false);
        let mut defs = Defs::new(&s, false);
        let mut report = Report::default();
        let n = normalize(root, &mut defs, &mut Budget::new(), &mut report).unwrap();
        assert!(!n.has_value_keywords());
        assert_eq!(n.any_of.len(), 1);
    }
}
