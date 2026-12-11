//! Schema rewrite for the direct Anthropic API native structured output.
//!
//! Copied from crates/paigasus-helikon-providers-bedrock/src/translate/native_schema.rs (SMA-848). Check a fix in one copy against the other.
//!
//! The policy is a denylist. The rewrite removes the keywords that the direct Anthropic API rejects
//! and keeps all other keywords. The direct Anthropic API does not enforce the removed limits.
//! The core function `validate_terminal` does not evaluate the JSON schema. It
//! checks that the result deserializes into the output type. A removed limit
//! that only the schema states (for example a `schemars` range) is not checked.
//!
//! An object node whose `required` names a property that `properties` does not
//! declare stays open, because `additionalProperties: false` would forbid that
//! required property.
//!
//! The rewrite does not visit `contains`, `dependentSchemas`, the tuple form of
//! `items`, or the sub-schemas under `additionalProperties`, `patternProperties`,
//! `prefixItems`, `unevaluatedProperties` and `propertyNames`. The rewrite
//! passes these through, and the direct Anthropic API decides on them. The rewrite removes `not`.
//!
//! A node with `allOf` gets no added `additionalProperties: false`. An `allOf`
//! member and every node below it stay open too, also through `properties`,
//! `items` and `$defs`. Closed members would reject the properties of the other
//! members, also on a nested property that two members both declare.
//!
//! An object node next to `oneOf` or `anyOf` (the schemars output for a
//! flattened tagged enum) stays open, also when it has no `properties`. A node
//! with `required` next to `oneOf` or `anyOf` is a flattened node too. The
//! branches of such a node stay open too. Their `properties` are closed again.
//!
//! A `const` or `enum` node lists whole values, so the node and every node
//! below it stay open.
//!
//! A local `$ref` inside a node that the rewrite keeps open marks its target as
//! open. This holds for an `allOf` member, a branch of a flattened node and a
//! node below `const` or `enum`. The target is a root `$defs` or `definitions`
//! entry. The target and every node below it stay open. A `$ref` inside an open
//! target opens its own target too.
//!
//! An entry that no open node references stays closed, also when a closed node
//! references it. The rewrite tracks only refs into the root `$defs` and
//! `definitions`. It does not track `#`, `#/properties/...`, `$anchor` or `$id`
//! refs.
//!
//! A node with a `$ref` and an object keyword (`properties`, `required` or
//! `type: object`), `allOf` or `anyOf` is a ref composition. The schemars
//! output for an internally tagged enum has this shape.
//! The node gets no added `additionalProperties: false`. Its `$ref` target and
//! its `anyOf` branches stay open. A plain `$ref` node without these keywords
//! does not change anything. A `$ref` inside an `anyOf` branch (the schemars
//! `Option<T>`) is not a composition.
//!
//! A composition node is an `allOf` node, a flattened node or a ref
//! composition. Its components are its `allOf` members, its `anyOf` branches
//! and its own `$ref`. An own property of the node stays open when a component
//! declares the same name. The property schema and every node below it stay
//! open. A component declares the names in its `properties`. It also declares
//! the names in the `properties` of its `allOf`, `anyOf`, `oneOf` and `$ref`
//! target.
//!
//! The rewrite reads only one level of a `$ref`, and only a ref to a whole root
//! `$defs` or `definitions` entry. It does not know the names of a component in
//! three conditions. The first is a `$ref` that does not point to a whole root
//! entry. The second is a missing entry. The third is an entry with its own
//! `$ref`, `allOf`, `anyOf` or `oneOf`. A `const` or `enum` component or entry
//! lists whole values, so its names are not known either.
//!
//! When the names of a component are not known, every part of the value below
//! the node stays open. These parts are the own properties, the `anyOf`
//! branches, the `items` and every node below them. The `$defs` of the node do
//! not change.
//!
//! A node with `items` and a `$ref`, `allOf` or `anyOf` is an array
//! composition. Each of these parts can limit the same items. Thus the node
//! stays open, and every part of its value below it stays open too. These parts
//! are its `items`, its `allOf` members and its `anyOf` branches. Its `$ref`
//! target stays open too. A `$ref` or an `anyOf` inside `items` (the schemars
//! `Vec<Option<T>>`) does not make an array composition.
//!
//! A composition node without own `items` can have parts with `items`. Its
//! `$ref` target, its `allOf` members and one chosen `anyOf` branch apply
//! together. When two of these have `items`, every part of the value below the
//! node stays open. Two `anyOf` branches do not count, because only one of them
//! applies. The rewrite looks into the nested `allOf`, `anyOf` and `oneOf` of a
//! part, and one level into its `$ref` target.
//!
//! An array keeps a closed item schema when no rule in this list keeps it open.
//!
//! Known limit: `prefixItems` and `contains` can also limit the items. They do
//! not make an array composition, so a closed item schema next to them can
//! reject a valid value.
//!
//! An `anyOf` branch keeps a property open when the parent, an `allOf` member
//! or the own `$ref` target declares the same name. A property that only one
//! side declares stays closed. A branch gives these names to the branches of
//! its own `anyOf` too, so a nested `anyOf` keeps the same properties open.

#[cfg_attr(not(test), allow(dead_code))]
mod check;
#[cfg_attr(not(test), allow(dead_code))]
mod close;
#[cfg(test)]
mod corpus;
#[cfg_attr(not(test), allow(dead_code))]
mod distribute;
#[cfg(test)]
mod equiv;
#[cfg_attr(not(test), allow(dead_code))]
mod error;
#[cfg_attr(not(test), allow(dead_code))]
mod input;
#[cfg_attr(not(test), allow(dead_code))]
mod merge;
#[cfg_attr(not(test), allow(dead_code))]
mod node;
#[cfg_attr(not(test), allow(dead_code))]
mod pipeline;
#[cfg_attr(not(test), allow(dead_code))]
mod refs;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use node::REMOVED_KEYWORDS;

/// Rewrite a raw JSON schema into the form that the direct Anthropic API native output accepts.
///
/// The function never fails and does not read the `Ruleset`.
pub(crate) fn native_output_schema(schema: &Value) -> Value {
    let mut ctx = Ctx {
        defs: def_names(schema),
        def_items: def_items(schema),
        ..Ctx::default()
    };
    let no_shared = BTreeSet::new();
    loop {
        let out = rewrite(&ctx, schema, false, false, true, &no_shared);
        let seen = ctx.seen.take();
        let new: Vec<String> = seen.difference(&ctx.forced_open).cloned().collect();
        if new.is_empty() {
            return out;
        }
        // The set grows on each run and the names are finite, so the loop ends.
        ctx.forced_open.extend(new);
    }
}

/// State that the rewrite shares between runs.
#[derive(Default)]
struct Ctx {
    /// Root definitions (`$defs/<name>` or `definitions/<name>`) that an open node references.
    forced_open: BTreeSet<String>,
    /// Definitions that the current run found referenced inside an open subtree.
    seen: RefCell<BTreeSet<String>>,
    /// The property names of each root definition. `None` marks an entry that
    /// composes further (`$ref`, `allOf`, `anyOf` or `oneOf`) or lists whole
    /// values (`const` or `enum`).
    defs: BTreeMap<String, Option<BTreeSet<String>>>,
    /// The root definitions that have an own `items`.
    def_items: BTreeSet<String>,
}

/// Collect the root `$defs` and `definitions` entries that have an own `items`.
fn def_items(schema: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for key in ["$defs", "definitions"] {
        if let Some(Value::Object(map)) = schema.get(key) {
            for (name, def) in map {
                if def.get("items").is_some() {
                    out.insert(format!("{key}/{name}"));
                }
            }
        }
    }
    out
}

/// Return the root definition key when `r` points to a whole root entry.
fn whole_def_key(r: &str) -> Option<String> {
    // `#/$defs/<name>` has two slashes. A deeper pointer is not the entry.
    let whole = r
        .strip_prefix('#')
        .and_then(percent_decode)
        .is_some_and(|f| f.matches('/').count() == 2);
    ref_target(r).filter(|_| whole)
}

/// Return `true` when the part `c` has `items`. Look into its `allOf`,
/// `anyOf` and `oneOf`, and one level into its `$ref` target.
fn has_items(ctx: &Ctx, c: &Value) -> bool {
    let Some(obj) = c.as_object() else {
        return false;
    };
    obj.contains_key("items")
        || obj
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(whole_def_key)
            .is_some_and(|k| ctx.def_items.contains(&k))
        || ["allOf", "anyOf", "oneOf"]
            .iter()
            .any(|k| parts(obj, k).iter().any(|p| has_items(ctx, p)))
}

/// Collect the inline property names of each root `$defs` and `definitions`
/// entry.
fn def_names(schema: &Value) -> BTreeMap<String, Option<BTreeSet<String>>> {
    let mut out = BTreeMap::new();
    for key in ["$defs", "definitions"] {
        if let Some(Value::Object(map)) = schema.get(key) {
            for (name, def) in map {
                let composes = def.as_object().is_some_and(|o| {
                    ["$ref", "allOf", "anyOf", "oneOf", "const", "enum"]
                        .iter()
                        .any(|k| o.contains_key(*k))
                });
                let names = (!composes).then(|| {
                    def.get("properties")
                        .and_then(Value::as_object)
                        .map(|p| p.keys().cloned().collect())
                        .unwrap_or_default()
                });
                out.insert(format!("{key}/{name}"), names);
            }
        }
    }
    out
}

/// Add the property names of the root definition that `r` points to. Return
/// `false` when the names are not known: the ref does not point to a whole
/// root entry, the entry does not exist, or the entry composes further.
fn ref_names(ctx: &Ctx, r: &Value, names: &mut BTreeSet<String>) -> bool {
    let Some(r) = r.as_str() else {
        return false;
    };
    match whole_def_key(r).and_then(|k| ctx.defs.get(&k)) {
        Some(Some(n)) => {
            names.extend(n.iter().cloned());
            true
        }
        _ => false,
    }
}

/// Return the root definition key (`$defs/<name>` or `definitions/<name>`) that a local `$ref`
/// points to. Return `None` for a ref that is not local.
fn ref_target(r: &str) -> Option<String> {
    let decoded = percent_decode(r.strip_prefix('#')?)?;
    let (kw, rest) = if let Some(rest) = decoded.strip_prefix("/$defs/") {
        ("$defs", rest)
    } else {
        ("definitions", decoded.strip_prefix("/definitions/")?)
    };
    let name = rest.split('/').next().unwrap_or(rest);
    if name.is_empty() {
        return None;
    }
    Some(format!(
        "{kw}/{}",
        name.replace("~1", "/").replace("~0", "~")
    ))
}

/// Decode `%XX` escapes in a URI fragment. Return `None` for an invalid escape.
fn percent_decode(f: &str) -> Option<String> {
    let b = f.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = f.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `open`: this node gets no added `additionalProperties`.
/// `subtree_open`: this node is inside an `allOf` member, below a `const` or
/// `enum` node, below a shared property of a composition node, or inside a
/// definition that an open node references. Every node below it stays open too, also through `properties`,
/// `items` and `$defs`.
/// `root`: this node is the root schema. Only its `$defs` and `definitions` are
/// targets of the local `$ref` tracking.
/// `shared`: the property names that this `anyOf` branch can share with its
/// composition parent: the parent's own names, the names of its `allOf`
/// members and the names of its `$ref` target. The rewrite keeps the schemas
/// of these properties open.
fn rewrite(
    ctx: &Ctx,
    v: &Value,
    open: bool,
    subtree_open: bool,
    root: bool,
    shared: &BTreeSet<String>,
) -> Value {
    let Some(obj) = v.as_object() else {
        return v.clone();
    };
    let mut m: Map<String, Value> = obj.clone();

    // 1. Keyword removal.
    for key in REMOVED_KEYWORDS {
        m.remove(key);
    }
    if m.get("minItems")
        .and_then(Value::as_f64)
        .is_some_and(|n| n > 1.0)
    {
        m.remove("minItems");
    }

    // 2. `oneOf` becomes `anyOf`.
    if let Some(one) = m.remove("oneOf") {
        if m.contains_key("anyOf") {
            let entry = serde_json::json!({ "anyOf": one });
            match m.get_mut("allOf") {
                Some(Value::Array(all)) => all.push(entry),
                // A missing or malformed (non-array) `allOf` is replaced by the new one.
                _ => {
                    m.insert("allOf".to_owned(), Value::Array(vec![entry]));
                }
            }
        } else {
            m.insert("anyOf".to_owned(), one);
        }
    }

    // 3. Object nodes get `additionalProperties: false` unless they are a map shape.
    let is_object = match m.get("type") {
        Some(Value::String(t)) => t == "object",
        Some(Value::Array(a)) => a.iter().any(|t| t == "object"),
        _ => false,
    } || m.contains_key("properties");
    // A `const` or `enum` node lists whole values. Closing it would reject them.
    let is_map = [
        "additionalProperties",
        "patternProperties",
        "propertyNames",
        "const",
        "enum",
    ]
    .iter()
    .any(|k| m.contains_key(*k));
    let has_all_of = m.contains_key("allOf");
    // An object node or a node with `required` next to `anyOf` is a flattened
    // composition. The parent and the branches each hold a part of the
    // properties. The parent can have no `properties` of its own. A root
    // `anyOf` without an object type or `required` (the schemars
    // `Option<Struct>`) is not flattened.
    let is_flattened = (is_object || m.contains_key("required")) && m.contains_key("anyOf");
    // A node with `$ref` and an object keyword, `allOf` or `anyOf` is a
    // composition. The target declares other properties than the node. Closing
    // either would reject the properties of the other.
    let is_ref_composition = m.contains_key("$ref")
        && (m.contains_key("properties")
            || m.contains_key("required")
            || m.contains_key("allOf")
            || m.contains_key("anyOf")
            || is_object);
    // A node with `items` and a `$ref`, `allOf` or `anyOf` is an array
    // composition. Its parts can each constrain the items, so the node and its
    // whole value subtree stay open.
    let is_array_composition = m.contains_key("items")
        && (m.contains_key("$ref") || has_all_of || m.contains_key("anyOf"));
    let open = open || subtree_open || is_array_composition;
    let child_open = open || has_all_of || is_flattened || is_ref_composition;
    // A `const` or `enum` node lists whole values. A closed object below it would
    // reject the listed values.
    let subtree_open = subtree_open || m.contains_key("const") || m.contains_key("enum");
    if open || subtree_open || is_ref_composition {
        if let Some(target) = m.get("$ref").and_then(Value::as_str).and_then(ref_target) {
            ctx.seen.borrow_mut().insert(target);
        }
    }
    // `required` does not declare a property. A required name that `properties`
    // does not declare would be forbidden by `additionalProperties: false`.
    let requires_undeclared = m
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|req| {
            let props = m.get("properties").and_then(Value::as_object);
            req.iter().any(|n| {
                n.as_str()
                    .is_none_or(|n| !props.is_some_and(|p| p.contains_key(n)))
            })
        });
    if is_object && !is_map && !child_open && !requires_undeclared && !is_ref_composition {
        m.insert("additionalProperties".to_owned(), Value::Bool(false));
    }

    // 4. Recurse only into the subschema positions.
    // In a composition node, an own property stays open when a component can
    // declare the same name. A `$ref` declares the names of its root target.
    // When the names are not known, all own properties stay open.
    let mut own_shared = BTreeSet::new();
    // A node without own composition passes the inherited names on to the
    // branches of its `anyOf`.
    let mut branch_shared = shared.clone();
    // A composition with a component whose names are not known keeps every
    // part below it open.
    let mut names_unknown = false;
    if has_all_of || is_flattened || is_ref_composition {
        let own: BTreeSet<String> = m
            .get("properties")
            .and_then(Value::as_object)
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default();
        let mut member_names = BTreeSet::new();
        let members_known = m
            .get("$ref")
            .is_none_or(|r| ref_names(ctx, r, &mut member_names))
            && parts(&m, "allOf")
                .iter()
                .all(|p| declared_names(ctx, p, &mut member_names));
        let mut branch_names = BTreeSet::new();
        let branches_known = parts(&m, "anyOf")
            .iter()
            .all(|p| declared_names(ctx, p, &mut branch_names));
        // The `$ref` target, the `allOf` members and the chosen `anyOf` branch
        // apply together. When two of them have `items`, each limits the same
        // items, so every part stays open.
        let conjunct_items = usize::from(
            m.get("$ref")
                .is_some_and(|r| has_items(ctx, &serde_json::json!({ "$ref": r }))),
        ) + parts(&m, "allOf")
            .iter()
            .filter(|p| has_items(ctx, p))
            .count();
        let branch_items = parts(&m, "anyOf").iter().any(|p| has_items(ctx, p));
        let items_composed = conjunct_items + usize::from(branch_items) >= 2;
        names_unknown = !members_known || !branches_known || items_composed;
        own_shared.extend(
            own.iter()
                .filter(|k| member_names.contains(*k) || branch_names.contains(*k))
                .cloned(),
        );
        // A branch property stays open when the parent, an `allOf` member or
        // the `$ref` target can declare the same name.
        branch_shared.extend(own);
        branch_shared.extend(member_names);
    }
    let no_shared = BTreeSet::new();
    // The `$defs` below keep the old `subtree_open`. They are not parts of the
    // value that this node describes.
    let part_open = subtree_open || names_unknown || is_array_composition;
    if let Some(Value::Object(map)) = m.get_mut("properties") {
        for (name, child) in map.iter_mut() {
            let sub = part_open || own_shared.contains(name) || shared.contains(name);
            *child = rewrite(ctx, child, false, sub, false, &no_shared);
        }
    }
    for key in ["$defs", "definitions"] {
        if let Some(Value::Object(map)) = m.get_mut(key) {
            for (name, child) in map.iter_mut() {
                let forced = root && ctx.forced_open.contains(&format!("{key}/{name}"));
                *child = if forced {
                    rewrite(ctx, child, true, true, false, &no_shared)
                } else {
                    rewrite(ctx, child, false, subtree_open, false, &no_shared)
                };
            }
        }
    }
    if let Some(Value::Array(arr)) = m.get_mut("anyOf") {
        for child in arr.iter_mut() {
            *child = rewrite(ctx, child, child_open, part_open, false, &branch_shared);
        }
    }
    if let Some(Value::Array(arr)) = m.get_mut("allOf") {
        for child in arr.iter_mut() {
            *child = rewrite(ctx, child, true, true, false, &no_shared);
        }
    }
    if let Some(items @ Value::Object(_)) = m.get_mut("items") {
        *items = rewrite(ctx, items, false, part_open, false, &no_shared);
    }
    Value::Object(m)
}

/// Return the array under `key`, or an empty slice.
fn parts<'a>(m: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    match m.get(key) {
        Some(Value::Array(a)) => a,
        _ => &[],
    }
}

/// Add the property names that the component `c` declares to `names`. Look
/// into its `properties`, the root target of its `$ref` (one level), and its
/// `allOf`, `anyOf` and `oneOf`. Return `false` when the names are not known.
/// A `const` or `enum` component lists whole values, so its names are not
/// known.
fn declared_names(ctx: &Ctx, c: &Value, names: &mut BTreeSet<String>) -> bool {
    let Some(obj) = c.as_object() else {
        return true;
    };
    if obj.contains_key("const") || obj.contains_key("enum") {
        return false;
    }
    let ref_known = obj.get("$ref").is_none_or(|r| ref_names(ctx, r, names));
    if let Some(Value::Object(p)) = obj.get("properties") {
        names.extend(p.keys().cloned());
    }
    ref_known
        && ["allOf", "anyOf", "oneOf"]
            .iter()
            .all(|k| parts(obj, k).iter().all(|p| declared_names(ctx, p, names)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kind() -> Value {
        json!({"$schema":"https://json-schema.org/draft/2020-12/schema","title":"Kind","description":"The kind of a transaction.","oneOf":[{"description":"Money in.","type":"string","const":"deposit"},{"description":"Money out.","type":"string","const":"withdrawal"}]})
    }
    fn option_kind() -> Value {
        json!({"$schema":"https://json-schema.org/draft/2020-12/schema","title":"Nullable_Kind","anyOf":[{"$ref":"#/$defs/Kind"},{"type":"null"}],"$defs":{"Kind":{"description":"The kind of a transaction.","oneOf":[{"description":"Money in.","type":"string","const":"deposit"},{"description":"Money out.","type":"string","const":"withdrawal"}]}}})
    }
    fn option_money() -> Value {
        json!({"$schema":"https://json-schema.org/draft/2020-12/schema","title":"Nullable_Money","anyOf":[{"$ref":"#/$defs/Money"},{"type":"null"}],"$defs":{"Money":{"type":"object","properties":{"amount":{"type":"number","format":"double"},"currency":{"type":"string"}},"required":["amount","currency"]}}})
    }
    fn transaction() -> Value {
        json!({"$schema":"https://json-schema.org/draft/2020-12/schema","title":"Transaction","type":"object","properties":{"count":{"type":"integer","format":"uint32","minimum":0},"kind":{"anyOf":[{"$ref":"#/$defs/Kind"},{"type":"null"}]},"money":{"anyOf":[{"$ref":"#/$defs/Money"},{"type":"null"}]},"tags":{"type":"object","additionalProperties":{"type":"string"}}},"required":["count","tags"],"$defs":{"Kind":{"description":"The kind of a transaction.","oneOf":[{"description":"Money in.","type":"string","const":"deposit"},{"description":"Money out.","type":"string","const":"withdrawal"}]},"Money":{"type":"object","properties":{"amount":{"type":"number","format":"double"},"currency":{"type":"string"}},"required":["amount","currency"]}}})
    }
    fn node() -> Value {
        json!({"$schema":"https://json-schema.org/draft/2020-12/schema","title":"Node","type":"object","properties":{"children":{"type":"array","items":{"$ref":"#"}},"name":{"type":"string"}},"required":["name","children"]})
    }

    #[test]
    fn native_schema_adds_additional_properties_false_to_object_nodes() {
        assert_eq!(
            native_output_schema(&json!({"type":"object"})),
            json!({"type":"object","additionalProperties":false})
        );
        assert_eq!(
            native_output_schema(&json!({"type":["object","null"]})),
            json!({"type":["object","null"],"additionalProperties":false})
        );
        assert_eq!(
            native_output_schema(&json!({"properties":{"a":{"type":"string"}}})),
            json!({"properties":{"a":{"type":"string"}},"additionalProperties":false})
        );
        assert_eq!(
            native_output_schema(&json!({"type":"string"})),
            json!({"type":"string"})
        );
    }

    #[test]
    fn native_schema_properties_next_to_one_of_stay_open() {
        let out = native_output_schema(
            &json!({"type":"object","properties":{"amount":{"type":"number","format":"double"}},"required":["amount"],"oneOf":[{"type":"object","properties":{"kind":{"type":"string","const":"card"},"last4":{"type":"string"}},"required":["kind","last4"]},{"type":"object","properties":{"kind":{"type":"string","const":"cash"}},"required":["kind"]}]}),
        );
        assert!(out.get("oneOf").is_none());
        assert_eq!(out["required"], json!(["amount"]));
        assert!(out.get("additionalProperties").is_none());
        let branches = out["anyOf"].as_array().expect("anyOf array");
        assert_eq!(branches.len(), 2);
        for branch in branches {
            assert!(branch.get("additionalProperties").is_none());
            assert!(branch.get("required").is_some());
        }
    }

    #[test]
    fn native_schema_object_next_to_one_of_without_properties_stays_open() {
        let out = native_output_schema(
            &json!({"type":"object","oneOf":[{"type":"object","properties":{"kind":{"const":"a"}},"required":["kind"]},{"type":"object","properties":{"kind":{"const":"b"}},"required":["kind"]}]}),
        );
        assert!(out.get("oneOf").is_none());
        assert!(out.get("additionalProperties").is_none());
        let branches = out["anyOf"].as_array().expect("anyOf array");
        assert_eq!(branches.len(), 2);
        for branch in branches {
            assert!(branch.get("additionalProperties").is_none());
        }
    }

    #[test]
    fn native_schema_renames_one_of_to_any_of() {
        assert_eq!(
            native_output_schema(&json!({"oneOf":[{"type":"string"},{"type":"integer"}]})),
            json!({"anyOf":[{"type":"string"},{"type":"integer"}]})
        );
    }

    #[test]
    fn native_schema_removes_numeric_limits() {
        assert_eq!(
            native_output_schema(
                &json!({"type":"number","minimum":0,"maximum":9,"exclusiveMinimum":0,"exclusiveMaximum":9,"multipleOf":2})
            ),
            json!({"type":"number"})
        );
    }

    #[test]
    fn native_schema_removes_max_items_and_unique_items() {
        assert_eq!(
            native_output_schema(&json!({"type":"array","maxItems":3,"uniqueItems":true})),
            json!({"type":"array"})
        );
    }

    #[test]
    fn native_schema_removes_min_items_above_one_keeps_zero_and_one() {
        for (n, kept) in [(0, true), (1, true), (2, false)] {
            let out = native_output_schema(&json!({"type":"array","minItems":n}));
            let expected = if kept {
                json!({"type":"array","minItems":n})
            } else {
                json!({"type":"array"})
            };
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn native_schema_removes_not_if_then_else() {
        assert_eq!(
            native_output_schema(
                &json!({"type":"string","not":{"const":"x"},"if":{},"then":{},"else":{}})
            ),
            json!({"type":"string"})
        );
    }

    #[test]
    fn native_schema_keeps_other_keywords() {
        let s = json!({"$schema":"https://json-schema.org/draft/2020-12/schema","title":"T","description":"d","type":"string","enum":["a","b"],"const":"a","format":"date","pattern":"^a","minLength":1,"maxLength":5,"default":"a","examples":["a"]});
        assert_eq!(native_output_schema(&s), s);
        // `required` names `a`, which `properties` does not declare. Closing the
        // node would forbid `a`, so the node stays open.
        assert_eq!(
            native_output_schema(&json!({"type":"object","required":["a"]})),
            json!({"type":"object","required":["a"]})
        );
    }

    #[test]
    fn native_schema_closes_object_when_required_names_are_declared() {
        assert_eq!(
            native_output_schema(
                &json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a"]})
            ),
            json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a"],"additionalProperties":false})
        );
        assert_eq!(
            native_output_schema(
                &json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a","b"]})
            ),
            json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a","b"]})
        );
    }

    #[test]
    fn native_schema_recurses_into_subschemas() {
        let input = json!({
            "type":"object",
            "properties":{
                "a":{"type":"object","properties":{"n":{"type":"number","minimum":1}}},
                "b":{"type":"array","items":{"type":"object","properties":{"n":{"type":"integer","minimum":1}}}}
            },
            "$defs":{"D":{"type":"object","properties":{"n":{"type":"number","minimum":1}}}},
            "definitions":{"E":{"type":"object","properties":{"n":{"type":"number","minimum":1}}}},
            "anyOf":[{"type":"object","properties":{"n":{"type":"number","minimum":1}}}],
            "allOf":[{"type":"object","properties":{"n":{"type":"number","minimum":1}}}]
        });
        let nested = json!({"type":"object","properties":{"n":{"type":"number"}},"additionalProperties":false});
        let open = json!({"type":"object","properties":{"n":{"type":"number"}}});
        let expected = json!({
            "type":"object",
            "properties":{
                "a":nested.clone(),
                "b":{"type":"array","items":{"type":"object","properties":{"n":{"type":"integer"}},"additionalProperties":false}}
            },
            "$defs":{"D":nested.clone()},
            "definitions":{"E":nested.clone()},
            "anyOf":[open.clone()],
            "allOf":[open]
        });
        assert_eq!(native_output_schema(&input), expected);
    }

    #[test]
    fn native_schema_passes_through_unsafe_shapes() {
        for s in [
            json!({"type":"object","additionalProperties":true}),
            json!({"type":"object","additionalProperties":{"type":"string"}}),
            json!({"type":"object","patternProperties":{"^a":{"type":"string"}}}),
            json!({"type":"object","propertyNames":{"pattern":"^a"}}),
            json!({"type":"object","const":{"kind":"deposit"}}),
            json!({"type":"object","enum":[{"kind":"deposit"},{"kind":"withdrawal"}]}),
            json!({"type":"array","prefixItems":[{"type":"string"}]}),
            json!(true),
            json!({}),
            json!({"type":"array","items":{"$ref":"#"}}),
        ] {
            assert_eq!(native_output_schema(&s), s);
        }
    }

    #[test]
    fn native_schema_keeps_property_names_and_values_that_match_keywords() {
        let input = json!({"type":"object","properties":{"minimum":{"type":"number"},"not":{"type":"string"},"if":{"type":"boolean"}},"default":{"minimum":5,"not":1},"examples":[{"maximum":2}]});
        let mut expected = input.clone();
        expected["additionalProperties"] = json!(false);
        assert_eq!(native_output_schema(&input), expected);
    }

    #[test]
    fn native_schema_one_of_next_to_any_of_keeps_both() {
        assert_eq!(
            native_output_schema(
                &json!({"anyOf":[{"type":"string"}],"oneOf":[{"minLength":1},{"maxLength":9}]})
            ),
            json!({"anyOf":[{"type":"string"}],"allOf":[{"anyOf":[{"minLength":1},{"maxLength":9}]}]})
        );
    }

    #[test]
    fn native_schema_schemars_unit_enum_with_docs() {
        let mut expected = kind();
        let one = expected.as_object_mut().unwrap().remove("oneOf").unwrap();
        expected["anyOf"] = one;
        assert_eq!(native_output_schema(&kind()), expected);
    }

    #[test]
    fn native_schema_schemars_option_enum() {
        let mut expected = option_kind();
        let d = expected["$defs"]["Kind"].as_object_mut().unwrap();
        let one = d.remove("oneOf").unwrap();
        d.insert("anyOf".to_owned(), one);
        assert_eq!(native_output_schema(&option_kind()), expected);
    }

    #[test]
    fn native_schema_schemars_option_struct() {
        let mut expected = option_money();
        expected["$defs"]["Money"]["additionalProperties"] = json!(false);
        assert_eq!(native_output_schema(&option_money()), expected);
    }

    #[test]
    fn native_schema_schemars_u32_fields() {
        let out = native_output_schema(&transaction());
        assert_eq!(
            out["properties"]["count"],
            json!({"type":"integer","format":"uint32"})
        );
        assert_eq!(out["additionalProperties"], json!(false));
        assert_eq!(out["$defs"]["Money"]["additionalProperties"], json!(false));
    }

    #[test]
    fn native_schema_schemars_hashmap_field_passes_through() {
        let out = native_output_schema(&transaction());
        assert_eq!(
            out["properties"]["tags"],
            json!({"type":"object","additionalProperties":{"type":"string"}})
        );
    }

    #[test]
    fn native_schema_schemars_recursive_type_passes_through() {
        let out = native_output_schema(&node());
        assert_eq!(out["properties"]["children"]["items"], json!({"$ref":"#"}));
        assert_eq!(out["additionalProperties"], json!(false));
    }

    #[test]
    fn native_schema_all_of_members_stay_open() {
        let input = json!({"allOf":[{"type":"object","properties":{"a":{}}},{"type":"object","properties":{"b":{}}}]});
        assert_eq!(native_output_schema(&input), input);
    }

    #[test]
    fn native_schema_merged_one_of_branches_stay_open() {
        let input = json!({"anyOf":[{"type":"object","properties":{"a":{}}}],"oneOf":[{"type":"object","properties":{"b":{},"n":{"type":"number"}},"minimum":3}]});
        let out = native_output_schema(&input);
        assert_eq!(
            out,
            json!({"anyOf":[{"type":"object","properties":{"a":{}}}],"allOf":[{"anyOf":[{"type":"object","properties":{"b":{},"n":{"type":"number"}}}]}]})
        );
    }

    #[test]
    fn native_schema_nested_property_under_all_of_stays_open() {
        let input = json!({"allOf":[{"type":"object","properties":{"p":{"type":"object","properties":{"x":{"type":"string"}},"$defs":{"D":{"type":"object"}}},"q":{"type":"array","items":{"type":"object"}}}}]});
        assert_eq!(native_output_schema(&input), input);
    }

    #[test]
    fn native_schema_objects_below_const_and_enum_stay_open() {
        // `const` and `enum` list whole values. A closed nested object would
        // reject the listed values.
        for s in [
            json!({"type":"object","properties":{"p":{"type":"object"}},"const":{"p":{"a":1}}}),
            json!({"type":"object","properties":{"p":{"type":"object"}},"enum":[{"p":{"a":1}}]}),
            json!({"type":"array","items":{"type":"object"},"const":[{"a":1}]}),
            json!({"type":"object","anyOf":[{"type":"object","properties":{"q":{"type":"object"}}}],"const":{"q":{"a":1}}}),
        ] {
            assert_eq!(native_output_schema(&s), s);
        }
        // A struct with a `const` leaf is still closed.
        assert_eq!(
            native_output_schema(
                &json!({"type":"object","properties":{"kind":{"type":"string","const":"card"}}})
            ),
            json!({"type":"object","properties":{"kind":{"type":"string","const":"card"}},"additionalProperties":false})
        );
    }

    #[test]
    fn native_schema_shared_nested_property_under_all_of_stays_open() {
        // Two members declare `p` with different fields. A closed `p` in each
        // member would reject the field of the other member.
        let input = json!({"allOf":[
            {"type":"object","properties":{"p":{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]}},"required":["p"]},
            {"type":"object","properties":{"p":{"type":"object","properties":{"y":{"type":"string"}},"required":["y"]}},"required":["p"]}
        ]});
        assert_eq!(native_output_schema(&input), input);
    }

    #[test]
    fn native_schema_tuple_items_array_is_kept() {
        let s = json!({"type":"array","items":[{"type":"object","properties":{"a":{}}},{"type":"number","minimum":1}]});
        assert_eq!(native_output_schema(&s), s);
    }

    #[test]
    fn native_schema_properties_with_pattern_properties_not_closed() {
        let s = json!({"type":"object","properties":{"a":{"type":"string"}},"patternProperties":{"^b":{"type":"string"}}});
        assert_eq!(native_output_schema(&s), s);
    }

    #[test]
    fn all_of_ref_targets_stay_open() {
        let out = native_output_schema(
            &json!({"type":"object","allOf":[{"$ref":"#/$defs/A"},{"$ref":"#/$defs/B"}],"$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},"B":{"type":"object","properties":{"b":{"type":"string"}},"required":["b"]}}}),
        );
        for n in ["A", "B"] {
            assert!(out["$defs"][n].get("additionalProperties").is_none());
        }
        assert_eq!(
            out["$defs"]["A"]["properties"],
            json!({"a":{"type":"string"}})
        );
    }

    #[test]
    fn ref_target_used_only_outside_all_of_stays_closed() {
        let out = native_output_schema(
            &json!({"type":"object","properties":{"m":{"$ref":"#/$defs/M"}},"allOf":[{"type":"object","properties":{"z":{"type":"string"}}}],"$defs":{"M":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        );
        assert_eq!(out["$defs"]["M"]["additionalProperties"], json!(false));
    }

    #[test]
    fn ref_target_opened_transitively() {
        let out = native_output_schema(
            &json!({"type":"object","properties":{"c":{"$ref":"#/$defs/C"}},"allOf":[{"$ref":"#/$defs/A"}],"$defs":{
            "A":{"type":"object","properties":{"b":{"$ref":"#/$defs/B"}}},
            "B":{"type":"object","properties":{"x":{"type":"object","properties":{"y":{"type":"string"}}}}},
            "C":{"type":"object","properties":{"c":{"type":"string"}}}}}),
        );
        assert!(out["$defs"]["A"].get("additionalProperties").is_none());
        assert!(out["$defs"]["B"].get("additionalProperties").is_none());
        assert!(out["$defs"]["B"]["properties"]["x"]
            .get("additionalProperties")
            .is_none());
        assert_eq!(out["$defs"]["C"]["additionalProperties"], json!(false));
    }

    #[test]
    fn cyclic_refs_terminate() {
        let out = native_output_schema(
            &json!({"type":"object","allOf":[{"$ref":"#/$defs/A"},{"$ref":"#/$defs/B"}],"$defs":{
            "A":{"type":"object","properties":{"b":{"$ref":"#/$defs/B"}}},
            "B":{"type":"object","properties":{"a":{"$ref":"#/$defs/A"}}}}}),
        );
        assert!(out["$defs"]["A"].get("additionalProperties").is_none());
        assert!(out["$defs"]["B"].get("additionalProperties").is_none());
    }

    #[test]
    fn definitions_keyword_also_handled() {
        let out = native_output_schema(
            &json!({"type":"object","allOf":[{"$ref":"#/definitions/A"},{"$ref":"#/definitions/B"}],"definitions":{"A":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},"B":{"type":"object","properties":{"b":{"type":"string"}},"required":["b"]}}}),
        );
        for n in ["A", "B"] {
            assert!(out["definitions"][n].get("additionalProperties").is_none());
        }
    }

    fn shared_flattened(keyword: &str) -> Value {
        json!({"type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]},
            "q":{"type":"object","properties":{"z":{"type":"string"}}}},
            keyword:[{"type":"object","properties":{"p":{"type":"object","properties":{"y":{"type":"string"}},"required":["y"]}}}]})
    }

    fn assert_shared_flattened_open(out: &Value, keyword: &str) {
        assert!(out.get("additionalProperties").is_none());
        let branch = &out[keyword][0];
        assert!(branch.get("additionalProperties").is_none());
        assert!(out["properties"]["p"].get("additionalProperties").is_none());
        assert!(branch["properties"]["p"]
            .get("additionalProperties")
            .is_none());
        assert_eq!(out["properties"]["q"]["additionalProperties"], json!(false));
    }

    #[test]
    fn shared_flattened_property_stays_open() {
        let out = native_output_schema(&shared_flattened("anyOf"));
        assert_shared_flattened_open(&out, "anyOf");
    }

    #[test]
    fn shared_flattened_property_from_one_of() {
        let out = native_output_schema(&shared_flattened("oneOf"));
        assert!(out.get("oneOf").is_none());
        assert_shared_flattened_open(&out, "anyOf");
    }

    #[test]
    fn shared_flattened_property_ref_opens_target() {
        let out = native_output_schema(
            &json!({"type":"object","properties":{"p":{"$ref":"#/$defs/P"}},"anyOf":[{"type":"object","properties":{"p":{"type":"object","properties":{"y":{"type":"string"}}}}}],"$defs":{"P":{"type":"object","properties":{"x":{"type":"string"}}},"Q":{"type":"object","properties":{"x":{"type":"string"}}}}}),
        );
        assert!(out["$defs"]["P"].get("additionalProperties").is_none());
        assert_eq!(out["$defs"]["Q"]["additionalProperties"], json!(false));
    }

    #[test]
    fn flattened_untagged_ref_branches_open_their_targets() {
        let out = native_output_schema(
            &json!({"type":"object","properties":{"x":{"type":"string"}},"required":["x"],"anyOf":[{"$ref":"#/$defs/A"},{"$ref":"#/$defs/B"}],"$defs":{
            "A":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},
            "B":{"type":"object","properties":{"b":{"type":"string"}},"required":["b"]}}}),
        );
        assert!(out["$defs"]["A"].get("additionalProperties").is_none());
        assert!(out["$defs"]["B"].get("additionalProperties").is_none());
    }

    #[test]
    fn option_struct_root_keeps_target_closed() {
        let out = native_output_schema(
            &json!({"anyOf":[{"$ref":"#/$defs/S"},{"type":"null"}],"$defs":{"S":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        );
        assert_eq!(out["$defs"]["S"]["additionalProperties"], json!(false));
    }

    #[test]
    fn internally_tagged_ref_branches_stay_open() {
        let out = native_output_schema(&json!({"oneOf":[
            {"$ref":"#/$defs/A","type":"object","properties":{"t":{"const":"A"}},"required":["t"]},
            {"$ref":"#/$defs/B","type":"object","properties":{"t":{"const":"B"}},"required":["t"]}],
            "$defs":{
            "A":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},
            "B":{"type":"object","properties":{"b":{"type":"string"}},"required":["b"]}}}));
        for i in 0..2 {
            assert!(out["anyOf"][i].get("additionalProperties").is_none());
        }
        assert!(out["$defs"]["A"].get("additionalProperties").is_none());
        assert!(out["$defs"]["B"].get("additionalProperties").is_none());
    }

    #[test]
    fn plain_ref_from_closed_property_keeps_target_closed() {
        let out = native_output_schema(
            &json!({"type":"object","properties":{"m":{"$ref":"#/$defs/M"}},"$defs":{"M":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        );
        assert_eq!(out["properties"]["m"], json!({"$ref":"#/$defs/M"}));
        assert_eq!(out["$defs"]["M"]["additionalProperties"], json!(false));
    }

    fn open_def_via_all_of(r: &str, name: &str) -> Value {
        native_output_schema(
            &json!({"allOf":[{"$ref":r}],"$defs":{name:{"type":"object","properties":{"a":{"type":"string"}}},"Other":{"type":"object"}}}),
        )
    }

    #[test]
    fn ref_pointer_escapes_are_decoded() {
        let out = open_def_via_all_of("#/$defs/a~1b", "a/b");
        assert!(out["$defs"]["a/b"].get("additionalProperties").is_none());
        let out = open_def_via_all_of("#/$defs/a~0b", "a~b");
        assert!(out["$defs"]["a~b"].get("additionalProperties").is_none());
        let out = open_def_via_all_of("#/$defs/a%20b", "a b");
        assert!(out["$defs"]["a b"].get("additionalProperties").is_none());
        assert_eq!(out["$defs"]["Other"]["additionalProperties"], json!(false));
        // An invalid escape is not tracked.
        let out = open_def_via_all_of("#/$defs/a%2", "a%2");
        assert_eq!(out["$defs"]["a%2"]["additionalProperties"], json!(false));
    }

    #[test]
    fn deep_ref_opens_the_whole_entry() {
        let out = native_output_schema(
            &json!({"allOf":[{"$ref":"#/$defs/O/$defs/X"}],"$defs":{"O":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        );
        assert!(out["$defs"]["O"].get("additionalProperties").is_none());
    }

    #[test]
    fn dangling_and_non_local_refs_change_nothing() {
        let input = json!({"allOf":[{"$ref":"#/$defs/Missing"},{"$ref":"https://x/y#/$defs/N"},{"$ref":"#"}],"$defs":{"N":{"type":"object","properties":{"a":{"type":"string"}}}}});
        let out = native_output_schema(&input);
        assert_eq!(out["$defs"]["N"]["additionalProperties"], json!(false));
        assert_eq!(out["allOf"], input["allOf"]);
    }

    #[test]
    fn non_root_defs_with_forced_name_stay_closed() {
        let out = native_output_schema(
            &json!({"type":"object","properties":{"p":{"type":"object","properties":{"z":{"type":"string"}},"$defs":{"A":{"type":"object","properties":{"n":{"type":"string"}}}}}},"allOf":[{"$ref":"#/$defs/A"}],"$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        );
        assert!(out["$defs"]["A"].get("additionalProperties").is_none());
        assert_eq!(
            out["properties"]["p"]["$defs"]["A"]["additionalProperties"],
            json!(false)
        );
    }

    fn closed(v: &Value) -> bool {
        v.get("additionalProperties") == Some(&json!(false))
    }

    #[test]
    fn ref_beside_all_of_opens_target() {
        let out = native_output_schema(
            &json!({"$ref":"#/$defs/A","allOf":[{"type":"object","properties":{"b":{"type":"string"}},"required":["b"]}],
            "$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]}}}),
        );
        assert!(out["$defs"]["A"].get("additionalProperties").is_none());
        assert!(out["allOf"][0].get("additionalProperties").is_none());
    }

    #[test]
    fn ref_beside_any_of_opens_target() {
        let out = native_output_schema(
            &json!({"$ref":"#/$defs/A","oneOf":[{"type":"object","properties":{"b":{"type":"string"}},"required":["b"]}],
            "$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]}}}),
        );
        assert!(out.get("oneOf").is_none());
        assert!(out["$defs"]["A"].get("additionalProperties").is_none());
        assert!(out["anyOf"][0].get("additionalProperties").is_none());
    }

    #[test]
    fn flattened_ref_branch_shares_property_name() {
        let out = native_output_schema(
            &json!({"type":"object","properties":{"p":{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]},
            "q":{"type":"object","properties":{"z":{"type":"string"}}}},
            "anyOf":[{"$ref":"#/$defs/B"}],
            "$defs":{"B":{"type":"object","properties":{"p":{"type":"object","properties":{"y":{"type":"string"}},"required":["y"]}}}}}),
        );
        assert!(out["properties"]["p"].get("additionalProperties").is_none());
        assert!(closed(&out["properties"]["q"]));
        assert!(out["$defs"]["B"]["properties"]["p"]
            .get("additionalProperties")
            .is_none());
    }

    #[test]
    fn ref_composition_own_property_shared_with_target_stays_open() {
        let out = native_output_schema(&json!({"$ref":"#/$defs/A","type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}}},
            "q":{"type":"object","properties":{"z":{"type":"string"}}}},
            "$defs":{"A":{"type":"object","properties":{"p":{"type":"object","properties":{"y":{"type":"string"}}}}}}}));
        assert!(out.get("additionalProperties").is_none());
        assert!(out["properties"]["p"].get("additionalProperties").is_none());
        assert!(closed(&out["properties"]["q"]));
        assert!(out["$defs"]["A"].get("additionalProperties").is_none());
    }

    #[test]
    fn plain_ref_property_keeps_target_closed() {
        let out = native_output_schema(
            &json!({"type":"object","properties":{"a":{"$ref":"#/$defs/A"}},"$defs":{"A":{"type":"object","properties":{"x":{"type":"string"}}}}}),
        );
        assert!(closed(&out));
        assert!(closed(&out["$defs"]["A"]));
    }

    #[test]
    fn flattened_inline_branches_without_shared_names_stay_closed() {
        let out = native_output_schema(
            &json!({"type":"object","properties":{"p":{"type":"object","properties":{"x":{"type":"string"}}}},
            "anyOf":[{"type":"object","properties":{"q":{"type":"object","properties":{"y":{"type":"string"}}}}},
            {"type":"object","properties":{"r":{"type":"object"}}}]}),
        );
        assert!(out.get("additionalProperties").is_none());
        assert!(closed(&out["properties"]["p"]));
        assert!(closed(&out["anyOf"][0]["properties"]["q"]));
        assert!(closed(&out["anyOf"][1]["properties"]["r"]));
    }

    #[test]
    fn all_of_member_shares_own_property_name() {
        let out = native_output_schema(&json!({"type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]},
            "q":{"type":"object","properties":{"z":{"type":"string"}}}},
            "allOf":[{"type":"object","properties":{"p":{"type":"object","properties":{"y":{"type":"string"}},"required":["y"]}}}]}));
        assert!(out["properties"]["p"].get("additionalProperties").is_none());
        assert!(closed(&out["properties"]["q"]));
    }

    #[test]
    fn all_of_ref_target_shares_own_property_name() {
        let out = native_output_schema(&json!({"type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}}},
            "q":{"type":"object","properties":{"z":{"type":"string"}}}},
            "allOf":[{"$ref":"#/$defs/A"}],
            "$defs":{"A":{"type":"object","properties":{"p":{"type":"object","properties":{"y":{"type":"string"}}}}}}}));
        assert!(out["properties"]["p"].get("additionalProperties").is_none());
        assert!(closed(&out["properties"]["q"]));
        assert!(out["$defs"]["A"].get("additionalProperties").is_none());
    }

    #[test]
    fn unknown_component_names_open_all_own_properties() {
        let own = json!({
            "p":{"type":"object","properties":{"x":{"type":"string"}}},
            "q":{"type":"object","properties":{"z":{"type":"string"}}}});
        // The target composes further, the ref is dangling, or the ref points
        // below the entry. The rewrite does not know the names.
        for r in ["#/$defs/A", "#/$defs/Missing", "#/$defs/C/properties/c"] {
            let out = native_output_schema(&json!({"type":"object","properties":own,
                "allOf":[{"$ref":r}],
                "$defs":{"A":{"allOf":[{"$ref":"#/$defs/B"}]},
                "B":{"type":"object","properties":{"p":{"type":"object"}}},
                "C":{"type":"object","properties":{"c":{"type":"object"}}}}}));
            for n in ["p", "q"] {
                assert!(
                    out["properties"][n].get("additionalProperties").is_none(),
                    "{r} {n}"
                );
            }
        }
    }

    fn branch_p_open(out: &Value) -> bool {
        out["anyOf"][0]["properties"]["p"]
            .get("additionalProperties")
            .is_none()
    }

    #[test]
    fn branch_property_shared_with_own_ref_target_stays_open() {
        let out = native_output_schema(&json!({"$ref":"#/$defs/A","type":"object",
            "anyOf":[{"type":"object","properties":{"p":{"type":"object","properties":{"x":{"type":"string"}}},"q":{"type":"object"}}}],
            "$defs":{"A":{"type":"object","properties":{"p":{"type":"object","properties":{"y":{"type":"string"}}}}}}}));
        assert!(branch_p_open(&out));
        assert!(closed(&out["anyOf"][0]["properties"]["q"]));
    }

    #[test]
    fn branch_property_shared_with_all_of_member_stays_open() {
        let out = native_output_schema(&json!({"type":"object",
            "anyOf":[{"type":"object","properties":{"p":{"type":"object","properties":{"x":{"type":"string"}}},"q":{"type":"object"}}}],
            "allOf":[{"type":"object","properties":{"p":{"type":"object","properties":{"y":{"type":"string"}}}}}]}));
        assert!(branch_p_open(&out));
        assert!(closed(&out["anyOf"][0]["properties"]["q"]));
    }

    #[test]
    fn unknown_all_of_member_opens_all_branch_properties() {
        let out = native_output_schema(&json!({"type":"object",
            "anyOf":[{"type":"object","properties":{"p":{"type":"object","properties":{"x":{"type":"string"}}}}}],
            "allOf":[{"$ref":"#/$defs/Missing"}]}));
        assert!(branch_p_open(&out));
    }

    #[test]
    fn unknown_any_of_branch_opens_all_own_properties() {
        for r in ["#/$defs/A", "#/$defs/Missing", "#/$defs/C/properties/c"] {
            let out = native_output_schema(&json!({"type":"object","properties":{
                "p":{"type":"object","properties":{"x":{"type":"string"}}},
                "q":{"type":"object","properties":{"z":{"type":"string"}}}},
                "anyOf":[{"$ref":r}],
                "$defs":{"A":{"allOf":[{"$ref":"#/$defs/B"}]},
                "B":{"type":"object","properties":{"p":{"type":"object"}}},
                "C":{"type":"object","properties":{"c":{"type":"object"}}}}}));
            for n in ["p", "q"] {
                assert!(
                    out["properties"][n].get("additionalProperties").is_none(),
                    "{r} {n}"
                );
            }
        }
    }

    #[test]
    fn alias_definition_is_not_known() {
        // `X` holds only a `$ref`. The rewrite does not follow a second level.
        let out = native_output_schema(&json!({"type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}}},
            "q":{"type":"object","properties":{"z":{"type":"string"}}}},
            "allOf":[{"$ref":"#/$defs/X"}],
            "$defs":{"X":{"$ref":"#/$defs/A"},
            "A":{"type":"object","properties":{"p":{"type":"object"}}}}}));
        for n in ["p", "q"] {
            assert!(out["properties"][n].get("additionalProperties").is_none());
        }
    }

    #[test]
    fn one_of_inside_a_member_declares_names() {
        let out = native_output_schema(&json!({"type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}}},
            "q":{"type":"object","properties":{"z":{"type":"string"}}}},
            "allOf":[{"oneOf":[{"type":"object","properties":{"p":{"type":"object","properties":{"y":{"type":"string"}}}}}]}]}));
        assert!(out["properties"]["p"].get("additionalProperties").is_none());
        assert!(closed(&out["properties"]["q"]));
    }

    #[test]
    fn nested_any_of_branch_keeps_shared_property_open() {
        let out = native_output_schema(&json!({"type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]}},
            "anyOf":[{"anyOf":[{"properties":{"p":{"type":"object","properties":{"y":{"type":"string"}},"required":["y"]}}}]}]}));
        assert!(out["properties"]["p"].get("additionalProperties").is_none());
        assert!(out["anyOf"][0]["anyOf"][0]["properties"]["p"]
            .get("additionalProperties")
            .is_none());
    }

    #[test]
    fn const_component_opens_own_properties() {
        let out = native_output_schema(&json!({"type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]}},
            "allOf":[{"const":{"p":{"x":"a","y":"b"}}}]}));
        assert!(out["properties"]["p"].get("additionalProperties").is_none());
        // An `enum` entry behind a `$ref` is a whole value too.
        let out = native_output_schema(&json!({"type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]}},
            "allOf":[{"$ref":"#/$defs/E"}],
            "$defs":{"E":{"enum":[{"p":{"x":"a","y":"b"}}]}}}));
        assert!(out["properties"]["p"].get("additionalProperties").is_none());
    }

    #[test]
    fn non_clashing_inline_component_keeps_own_property_closed() {
        let out = native_output_schema(&json!({"type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}},"required":["x"]}},
            "allOf":[{"type":"object","properties":{"k":{"type":"string","const":"a"}}}]}));
        assert!(closed(&out["properties"]["p"]));
    }

    #[test]
    fn unknown_member_opens_nested_branch_properties() {
        let out = native_output_schema(&json!({"type":"object",
            "allOf":[{"const":{"p":{"x":"a","y":"b"}}}],
            "anyOf":[{"anyOf":[{"properties":{"p":{"type":"object","properties":{"x":{}},"required":["x"]}}}]}]}));
        assert!(out["anyOf"][0]["anyOf"][0]["properties"]["p"]
            .get("additionalProperties")
            .is_none());
    }

    #[test]
    fn array_with_all_of_keeps_items_open() {
        let out = native_output_schema(&json!({"type":"object","properties":{"rows":{
            "type":"array","items":{"type":"object","properties":{"x":{}},"required":["x"]},
            "allOf":[{"const":[{"x":"a","y":"b"}]}]}}}));
        assert!(out["properties"]["rows"]["items"]
            .get("additionalProperties")
            .is_none());
    }

    #[test]
    fn plain_array_of_struct_keeps_target_closed() {
        let out = native_output_schema(&json!({"type":"array","items":{"$ref":"#/$defs/A"},
            "$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}}}}}));
        assert!(closed(&out["$defs"]["A"]));
        let out = native_output_schema(
            &json!({"type":"array","items":{"type":"object","properties":{"a":{"type":"string"}}}}),
        );
        assert!(closed(&out["items"]));
    }

    #[test]
    fn known_composition_keeps_unrelated_parts_closed() {
        let out = native_output_schema(&json!({"type":"object","properties":{
            "p":{"type":"object","properties":{"x":{"type":"string"}}},
            "q":{"type":"array","items":{"type":"object","properties":{"z":{"type":"string"}}}}},
            "allOf":[{"$ref":"#/$defs/A"}],
            "anyOf":[{"type":"object","properties":{"r":{"type":"object"}}}],
            "$defs":{"A":{"type":"object","properties":{"p":{"type":"object"}},"required":["p"]},
            "B":{"type":"object","properties":{"b":{"type":"string"}}}}}));
        assert!(out["properties"]["p"].get("additionalProperties").is_none());
        assert!(closed(&out["properties"]["q"]["items"]));
        assert!(closed(&out["anyOf"][0]["properties"]["r"]));
        assert!(closed(&out["$defs"]["B"]));
    }

    #[test]
    fn array_with_any_of_keeps_items_open() {
        let out = native_output_schema(&json!({"type":"array",
            "items":{"type":"object","properties":{"x":{"type":"string"}}},
            "oneOf":[{"items":{"type":"object","properties":{"y":{"type":"string"}},"required":["y"]}}]}));
        assert!(out["items"].get("additionalProperties").is_none());
    }

    #[test]
    fn option_vec_of_struct_keeps_items_target_closed() {
        let out = native_output_schema(
            &json!({"anyOf":[{"type":"array","items":{"$ref":"#/$defs/A"}},{"type":"null"}],
            "$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        );
        assert!(closed(&out["$defs"]["A"]));
        let out = native_output_schema(
            &json!({"anyOf":[{"type":"array","items":{"type":"object","properties":{"a":{"type":"string"}}}},{"type":"null"}]}),
        );
        assert!(closed(&out["anyOf"][0]["items"]));
    }

    #[test]
    fn array_with_ref_beside_items_stays_open() {
        let out = native_output_schema(&json!({"type":"array","minItems":1,
            "items":{"type":"object","properties":{"x":{}},"required":["x"]},
            "$ref":"#/$defs/T",
            "$defs":{"T":{"type":"array","items":{"type":"object","properties":{"y":{}},"required":["y"]}}}}));
        assert!(out["items"].get("additionalProperties").is_none());
        assert!(out["$defs"]["T"]["items"]
            .get("additionalProperties")
            .is_none());
    }

    #[test]
    fn array_with_any_of_branch_items_stays_open() {
        let out = native_output_schema(&json!({"type":"array",
            "items":{"type":"object","properties":{"x":{}},"required":["x"]},
            "anyOf":[{"items":{"type":"object","properties":{"y":{}},"required":["y"]}}]}));
        assert!(out["items"].get("additionalProperties").is_none());
        assert!(out["anyOf"][0]["items"]
            .get("additionalProperties")
            .is_none());
    }

    #[test]
    fn vec_of_option_and_vec_of_vec_stay_closed() {
        let out = native_output_schema(
            &json!({"type":"array","items":{"anyOf":[{"$ref":"#/$defs/A"},{"type":"null"}]},
            "$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        );
        assert!(closed(&out["$defs"]["A"]));
        let out = native_output_schema(
            &json!({"type":"array","items":{"type":"array","items":{"$ref":"#/$defs/B"}},
            "$defs":{"B":{"type":"object","properties":{"b":{"type":"string"}}}}}),
        );
        assert!(closed(&out["$defs"]["B"]));
    }

    fn ox() -> Value {
        json!({"type":"object","properties":{"x":{}},"required":["x"]})
    }
    fn oy() -> Value {
        json!({"type":"object","properties":{"y":{}},"required":["y"]})
    }

    #[test]
    fn array_with_all_of_member_items_stays_open() {
        let out =
            native_output_schema(&json!({"type":"array","items":ox(),"allOf":[{"items":oy()}]}));
        assert!(out["items"].get("additionalProperties").is_none());
        assert!(out["allOf"][0]["items"]
            .get("additionalProperties")
            .is_none());
    }

    #[test]
    fn ref_target_items_and_branch_items_stay_open() {
        // G1 and G10: no own `items`. The target and a branch have `items`.
        for branch in [json!({"items":oy()}), json!({"type":"array","items":oy()})] {
            let out = native_output_schema(&json!({"$ref":"#/$defs/T","anyOf":[branch],
                "$defs":{"T":{"type":"array","items":ox()}}}));
            assert!(out["anyOf"][0]["items"]
                .get("additionalProperties")
                .is_none());
            assert!(out["$defs"]["T"]["items"]
                .get("additionalProperties")
                .is_none());
        }
    }

    #[test]
    fn all_of_member_items_and_branch_items_stay_open() {
        // G2: no own `items`. An `allOf` member and a branch have `items`.
        let out = native_output_schema(&json!({"allOf":[{"items":ox()}],"anyOf":[{"items":oy()}]}));
        assert!(out["anyOf"][0]["items"]
            .get("additionalProperties")
            .is_none());
        assert!(out["allOf"][0]["items"]
            .get("additionalProperties")
            .is_none());
    }

    #[test]
    fn one_part_with_items_keeps_branch_items_closed() {
        // Only the branches have `items`. They are alternatives, so the
        // branch item schema stays closed.
        let out = native_output_schema(&json!({"allOf":[{"type":"array"}],
            "anyOf":[{"items":ox()},{"items":oy()}]}));
        assert!(closed(&out["anyOf"][0]["items"]));
        assert!(closed(&out["anyOf"][1]["items"]));
    }

    #[test]
    fn required_beside_any_of_keeps_branch_open() {
        let out = native_output_schema(&json!({"type":"object","properties":{
            "v":{"required":["q"],"anyOf":[{"type":"object","properties":{"p":{"type":"string"}},"required":["p"]}]}},
            "required":["v"]}));
        assert!(out["properties"]["v"]["anyOf"][0]
            .get("additionalProperties")
            .is_none());
        assert!(out["properties"]["v"].get("additionalProperties").is_none());
    }

    #[test]
    fn option_struct_root_without_required_keeps_target_closed() {
        let out = native_output_schema(&json!({"anyOf":[{"$ref":"#/$defs/A"},{"type":"null"}],
            "$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]}}}));
        assert!(closed(&out["$defs"]["A"]));
        assert!(out.get("additionalProperties").is_none());
    }
}
