//! Step 9 of the closed-schema transform: check that S' is inside the API subset (R2.3
//! property 1, R2.4 step 9).
//!
//! The check walks the serialized output, not the input. It walks the root and each kept root
//! entry one time. It does not follow a kept `$ref`. It walks only the subschema positions: the
//! values of `properties`, `items` in the schema form, and the members of `allOf` and `anyOf`.
//! It never walks `const`, `enum`, `default` and `examples`.
//!
//! A node in S' must be a schema object with a value keyword or an `anyOf`. The subset has no form
//! for "any value" and none for "no value" (R2.4 step 8), so `true`, `false` and a node with only
//! annotations fail the check. A malformed value of a keyword that the check reads (for example
//! `allOf: 5`) fails the check too. Step 0 rejects these forms in the input.
//!
//! A failed check is a bug in the transform. It gives the error `internal` with the pointer into
//! S'. The one exception is a leftover `unevaluatedProperties`, which gives the error
//! `unevaluatedProperties` (R2.5).

use serde_json::{Map, Value};

use super::error::{UnsupportedSchema, REMEDY_INTERNAL, REMEDY_STRUCT};
use super::input::{decode_fragment, escape, unescape};
use super::node::{TypeSet, ANNOTATIONS};

/// The keywords that the API accepts beside `anyOf` (probe cases 15, 16, 17, 34).
const ANY_OF_ANNOTATIONS: [&str; 4] = ["$schema", "title", "description", "default"];

/// The keywords that fail the check with any value. They are the R2.5 keywords that give an error
/// with any value, `oneOf` (the API rejects it, section 2; the transform writes `anyOf`), and
/// `$defs` and `definitions` (only the root can hold them, and the root is checked on its own).
const FORBIDDEN: [&str; 19] = [
    "patternProperties",
    "propertyNames",
    "prefixItems",
    "additionalItems",
    "unevaluatedItems",
    "contains",
    "minContains",
    "maxContains",
    "dependentRequired",
    "dependentSchemas",
    "dependencies",
    "minProperties",
    "maxProperties",
    "$anchor",
    "$dynamicRef",
    "$recursiveRef",
    "oneOf",
    "$defs",
    "definitions",
];

/// The keywords that make a node an object node (R2.3 property 1), besides an object `type`.
const OBJECT_KEYWORDS: [&str; 3] = ["properties", "required", "additionalProperties"];

/// Check that `s_prime` is inside the API subset (R2.3 property 1, R2.4 step 9).
///
/// # Errors
///
/// Returns `unevaluatedProperties` (remedy [`REMEDY_STRUCT`]) for a leftover
/// `unevaluatedProperties`, and `internal` (remedy [`REMEDY_INTERNAL`]) for every other node
/// outside the subset. The pointer points into `s_prime`.
pub(crate) fn check_subset(s_prime: &Value) -> Result<(), UnsupportedSchema> {
    let root = s_prime.as_object();
    let object_root = root.and_then(|m| m.get("type")) == Some(&Value::from("object"));
    let mut entries: Vec<(&str, &Map<String, Value>)> = Vec::new();
    for keyword in ["$defs", "definitions"] {
        if let Some(v) = root.and_then(|m| m.get(keyword)) {
            // `$defs` beside a root that is not `type: "object"` (cases 03, 04).
            match v.as_object() {
                Some(m) if object_root => entries.push((keyword, m)),
                _ => return Err(internal("")),
            }
        }
    }
    let check = Check {
        entries: &entries,
        object_root,
    };
    check.node(s_prime, "", false, true)?;
    for (keyword, defs) in &entries {
        for (name, entry) in *defs {
            check.node(entry, &format!("/{keyword}/{}", escape(name)), false, false)?;
        }
    }
    Ok(())
}

/// The error `internal` at `pointer`.
fn internal(pointer: &str) -> UnsupportedSchema {
    UnsupportedSchema::new("internal", pointer, REMEDY_INTERNAL)
}

/// Return `true` when the `type` value `v` names `name`.
fn has_type(v: Option<&Value>, name: &str) -> bool {
    match v {
        Some(Value::String(t)) => t == name,
        Some(Value::Array(ts)) => ts.iter().any(|t| t == name),
        _ => false,
    }
}

/// Return `true` for an object node: a node with an object keyword or an object `type`.
fn is_object_node(m: &Map<String, Value>) -> bool {
    has_type(m.get("type"), "object") || OBJECT_KEYWORDS.iter().any(|k| m.contains_key(*k))
}

/// Return `true` when the subtree of `v` has an object node. Used only for `then` and `else`.
fn has_object_node(v: &Value) -> bool {
    let Some(m) = v.as_object() else {
        return false;
    };
    if is_object_node(m) {
        return true;
    }
    let items: &[Value] = match m.get("items") {
        Some(Value::Array(a)) => a,
        Some(one) => std::slice::from_ref(one),
        None => &[],
    };
    let mut children = items
        .iter()
        .chain(["then", "else"].iter().filter_map(|k| m.get(*k)))
        .chain(
            ["allOf", "anyOf", "oneOf"]
                .iter()
                .filter_map(|k| m.get(*k).and_then(Value::as_array))
                .flatten(),
        );
    children.any(has_object_node)
}

/// The state of one step 9 walk.
struct Check<'a> {
    /// The kept root entries: the keyword (`$defs` or `definitions`) and its entries.
    entries: &'a [(&'a str, &'a Map<String, Value>)],
    /// The root is `type: "object"`.
    object_root: bool,
}

impl Check<'_> {
    /// Check the node `v` at the pointer `ptr` into S'. `in_all_of` is `true` inside an `allOf`
    /// member. `root` is `true` for the root of S' (its `$defs` were checked by the caller).
    fn node(
        &self,
        v: &Value,
        ptr: &str,
        in_all_of: bool,
        root: bool,
    ) -> Result<(), UnsupportedSchema> {
        // `true` and `false`: no form for "any value" or "no value".
        let Some(m) = v.as_object() else {
            return Err(internal(ptr));
        };
        if m.contains_key("unevaluatedProperties") {
            return Err(UnsupportedSchema::new(
                "unevaluatedProperties",
                ptr,
                REMEDY_STRUCT,
            ));
        }
        if m.contains_key("$ref") {
            return self.reference(m, ptr, in_all_of);
        }
        self.keywords(m, ptr, root)?;
        if let Some(branches) = m.get("anyOf") {
            if m.keys()
                .any(|k| k != "anyOf" && !ANY_OF_ANNOTATIONS.contains(&k.as_str()))
            {
                return Err(internal(ptr));
            }
            return self.members(branches, &format!("{ptr}/anyOf"), in_all_of, false);
        }
        // A node with only annotations accepts any value.
        if m.keys().all(|k| ANNOTATIONS.contains(&k.as_str())) {
            return Err(internal(ptr));
        }
        if is_object_node(m) {
            if !has_type(m.get("type"), "object")
                || m.get("additionalProperties") != Some(&Value::Bool(false))
            {
                return Err(internal(ptr));
            }
            match m.get("required") {
                Some(Value::Array(r)) if r.iter().all(Value::is_string) => {}
                None => {}
                Some(_) => return Err(internal(ptr)),
            }
            match m.get("properties") {
                Some(Value::Object(props)) => {
                    for (name, p) in props {
                        self.node(
                            p,
                            &format!("{ptr}/properties/{}", escape(name)),
                            in_all_of,
                            false,
                        )?;
                    }
                }
                None => {}
                Some(_) => return Err(internal(ptr)),
            }
        }
        match m.get("items") {
            Some(Value::Object(_)) => {
                self.node(&m["items"], &format!("{ptr}/items"), in_all_of, false)?
            }
            None => {}
            // A tuple `items` (R2.5) or a malformed value.
            Some(_) => return Err(internal(ptr)),
        }
        if let Some(members) = m.get("allOf") {
            self.members(members, &format!("{ptr}/allOf"), true, true)?;
        }
        Ok(())
    }

    /// Check the keywords of the node `m` that need no walk.
    fn keywords(
        &self,
        m: &Map<String, Value>,
        ptr: &str,
        root: bool,
    ) -> Result<(), UnsupportedSchema> {
        let complex = |v: &Value| v.is_object() || v.is_array();
        let bad = m.iter().any(|(k, v)| match k.as_str() {
            "$defs" | "definitions" if root => false,
            k if FORBIDDEN.contains(&k) => true,
            "$id" => !root,
            "additionalProperties" => v != &Value::Bool(false),
            "const" => complex(v),
            "enum" => !v
                .as_array()
                .is_some_and(|a| !a.is_empty() && !a.iter().any(complex)),
            "type" => TypeSet::parse(v).is_none_or(|t| t.is_empty()),
            "then" | "else" => has_object_node(v),
            _ => false,
        });
        if bad {
            return Err(internal(ptr));
        }
        Ok(())
    }

    /// Check the members of an `allOf` or the branches of an `anyOf` at `ptr`. Each `allOf`
    /// member must be a leaf: no object keyword, no `anyOf`, no `items` and no `array` type.
    fn members(
        &self,
        v: &Value,
        ptr: &str,
        in_all_of: bool,
        leaf: bool,
    ) -> Result<(), UnsupportedSchema> {
        let members = match v.as_array() {
            Some(a) if !a.is_empty() => a,
            // A malformed or empty composition is at the node that holds it.
            _ => return Err(internal(ptr.rsplit_once('/').map_or("", |(p, _)| p))),
        };
        for (i, member) in members.iter().enumerate() {
            let at = format!("{ptr}/{i}");
            if leaf {
                let not_leaf = member.as_object().is_some_and(|mm| {
                    is_object_node(mm)
                        || mm.contains_key("anyOf")
                        || mm.contains_key("items")
                        || has_type(mm.get("type"), "array")
                });
                if not_leaf {
                    return Err(internal(&at));
                }
            }
            self.node(member, &at, in_all_of, false)?;
        }
        Ok(())
    }

    /// Check a `$ref` node: a plain `$ref` (no other keyword), not inside an `allOf`, under a
    /// `type: "object"` root, to a whole kept root entry. Do not follow it.
    fn reference(
        &self,
        m: &Map<String, Value>,
        ptr: &str,
        in_all_of: bool,
    ) -> Result<(), UnsupportedSchema> {
        let target = m
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(decode_fragment);
        let kept = target.as_deref().and_then(|t| {
            let (keyword, name) = t.strip_prefix('/')?.split_once('/')?;
            if name.contains('/') {
                return None;
            }
            let name = unescape(name)?;
            self.entries
                .iter()
                .find(|(k, _)| *k == keyword)
                .filter(|(_, defs)| defs.contains_key(&name))
        });
        if m.len() != 1 || in_all_of || !self.object_root || kept.is_none() {
            return Err(internal(ptr));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn bad(v: Value) -> (&'static str, String) {
        let e = check_subset(&v).unwrap_err();
        (e.keyword, e.pointer)
    }

    #[test]
    fn check_accepts_a_kept_ref() {
        assert!(check_subset(&json!({"type":"object","properties":{"m":{"$ref":"#/$defs/M"}},"additionalProperties":false,
            "$defs":{"M":{"type":"object","properties":{},"additionalProperties":false}}})).is_ok());
    }
    #[test]
    fn check_rejects_an_open_object() {
        assert_eq!(
            bad(
                json!({"type":"object","properties":{"a":{"type":"object","properties":{}}},"additionalProperties":false})
            ),
            ("internal", "/properties/a".into())
        );
    }
    #[test]
    fn check_rejects_an_untyped_object_node() {
        assert_eq!(
            bad(json!({"properties":{},"additionalProperties":false})),
            ("internal", "#".into())
        );
    }
    #[test]
    fn check_rejects_a_ref_with_a_sibling() {
        assert_eq!(
            bad(
                json!({"type":"object","additionalProperties":false,"properties":{"m":{"$ref":"#/$defs/M","description":"x"}},
                "$defs":{"M":{"type":"string"}}})
            ),
            ("internal", "/properties/m".into())
        );
    }
    #[test]
    fn check_rejects_a_ref_in_all_of() {
        assert_eq!(
            bad(
                json!({"type":"object","additionalProperties":false,"properties":{"m":{"allOf":[{"$ref":"#/$defs/M"}]}},
                "$defs":{"M":{"type":"string"}}})
            ),
            ("internal", "/properties/m/allOf/0".into())
        );
    }
    #[test]
    fn check_rejects_a_ref_to_a_missing_entry() {
        assert_eq!(
            bad(
                json!({"type":"object","additionalProperties":false,"properties":{"m":{"$ref":"#/$defs/X"}}})
            ),
            ("internal", "/properties/m".into())
        );
    }
    #[test]
    fn check_rejects_defs_beside_a_root_any_of() {
        assert_eq!(
            bad(json!({"anyOf":[{"type":"string"}],"$defs":{"M":{"type":"string"}}})),
            ("internal", "#".into())
        );
    }
    #[test]
    fn check_rejects_nested_defs() {
        assert_eq!(
            bad(
                json!({"type":"object","additionalProperties":false,"properties":{"a":{"type":"string","$defs":{}}}})
            ),
            ("internal", "/properties/a".into())
        );
    }
    #[test]
    fn check_rejects_a_non_leaf_all_of_member() {
        assert_eq!(
            bad(json!({"type":"string","allOf":[{"anyOf":[{"type":"string"}]}]})),
            ("internal", "/allOf/0".into())
        );
    }
    #[test]
    fn check_rejects_a_value_keyword_beside_any_of() {
        assert_eq!(
            bad(json!({"type":"string","anyOf":[{"type":"string"}]})),
            ("internal", "#".into())
        );
    }
    #[test]
    fn check_rejects_an_error_list_keyword() {
        assert_eq!(
            bad(json!({"type":"object","additionalProperties":false,"patternProperties":{}})),
            ("internal", "#".into())
        );
    }
    #[test]
    fn check_rejects_a_leftover_unevaluated_properties() {
        assert_eq!(
            bad(json!({"anyOf":[{"type":"string"}],"unevaluatedProperties":false})).0,
            "unevaluatedProperties"
        );
    }

    // Added tests.

    #[test]
    fn check_errors_carry_the_internal_remedy_and_the_prefix() {
        use crate::translate::native_schema::error::{
            ERROR_PREFIX, REMEDY_INTERNAL, REMEDY_STRUCT,
        };
        let e = check_subset(&json!({"properties":{},"additionalProperties":false})).unwrap_err();
        assert_eq!(e.remedy, REMEDY_INTERNAL);
        assert!(e.to_string().starts_with(ERROR_PREFIX), "{e}");
        let e = check_subset(&json!({"anyOf":[{"type":"string"}],"unevaluatedProperties":false}))
            .unwrap_err();
        assert_eq!((e.pointer.as_str(), e.remedy), ("#", REMEDY_STRUCT));
    }
    #[test]
    fn check_accepts_the_proven_forms() {
        for s in [
            // Probe case 18 (a distributed flattened node).
            json!({"anyOf":[
                {"type":"object","properties":{"id":{"type":"string"},"x":{"type":"string"}},"required":["id","x"],"additionalProperties":false},
                {"type":"object","properties":{"id":{"type":"string"},"y":{"type":"number"}},"required":["id","y"],"additionalProperties":false}]}),
            // Annotations beside `anyOf` (cases 15, 16, 17, 34).
            json!({"$schema":"x","title":"t","description":"d","default":null,"anyOf":[{"type":"string"},{"type":"null"}]}),
            // `Option<T>` as `anyOf` of a kept `$ref` and `null`.
            json!({"type":"object","additionalProperties":false,"properties":{"o":{"anyOf":[{"$ref":"#/$defs/M"},{"type":"null"}]}},
                "$defs":{"M":{"type":"string"}}}),
            // A kept `$ref` as `items`, into `definitions`, and an entry with a kept `$ref`.
            json!({"type":"object","additionalProperties":false,"properties":{"l":{"type":"array","items":{"$ref":"#/definitions/A"}}},
                "definitions":{"A":{"$ref":"#/definitions/B"},"B":{"type":"object","additionalProperties":false}}}),
            // Leaf `allOf` with typeless members (cases 19, 52) and a nullable closed object (case 24).
            json!({"type":"object","additionalProperties":false,"properties":{
                "s":{"type":"string","allOf":[{"pattern":"^a"},{"pattern":"b$"}]},
                "n":{"type":["object","null"],"properties":{},"additionalProperties":false}}}),
            // Non-object roots (cases 37 to 43) and `anyOf` in `anyOf` (case 33).
            json!({"type":"string","enum":["A","B"]}),
            json!({"type":["number","string"],"pattern":"^[0-9]"}),
            json!({"anyOf":[{"anyOf":[{"type":"string"}]},{"type":"null"}]}),
            // Complex `default` and `examples` (cases 44 to 46), and `const` / `enum` values that
            // look like schemas are not walked.
            json!({"type":"object","additionalProperties":false,"default":{"a":1},"examples":[[1]],
                "properties":{"c":{"const":"x"},"e":{"enum":["properties",null]}}}),
            // A percent-escaped and a `~`-escaped entry name.
            json!({"type":"object","additionalProperties":false,"properties":{
                "a":{"$ref":"#/$defs/My%20Type"},"b":{"$ref":"#/$defs/a~1b"}},
                "$defs":{"My Type":{"type":"string"},"a/b":{"type":"string"}}}),
        ] {
            assert_eq!(check_subset(&s), Ok(()), "{s}");
        }
    }
    #[test]
    fn check_rejects_other_bad_forms() {
        let o =
            |p: Value| json!({"type":"object","additionalProperties":false,"properties":{"p":p}});
        for (s, ptr) in [
            // A closed object with no `type`, and a type without `object` beside `properties`.
            (
                o(json!({"required":["a"],"additionalProperties":false})),
                "/properties/p",
            ),
            (o(json!({"type":"string","properties":{}})), "/properties/p"),
            // A type array with `object` and no close.
            (o(json!({"type":["object","null"]})), "/properties/p"),
            // `additionalProperties` that is not `false`.
            (
                o(json!({"type":"object","additionalProperties":true})),
                "/properties/p",
            ),
            // `oneOf`, a complex `const`, a non-root `$id`, a tuple `items`.
            (o(json!({"oneOf":[{"type":"string"}]})), "/properties/p"),
            (o(json!({"const":{"a":1}})), "/properties/p"),
            (o(json!({"type":"string","$id":"x"})), "/properties/p"),
            (
                o(json!({"type":"array","items":[{"type":"string"}]})),
                "/properties/p",
            ),
            // `then` with an object keyword.
            (
                o(json!({"type":"string","then":{"required":["a"]}})),
                "/properties/p",
            ),
            // Any value and no value.
            (o(json!(true)), "/properties/p"),
            (o(json!(false)), "/properties/p"),
            (o(json!({"description":"any"})), "/properties/p"),
            // A malformed keyword value.
            (o(json!({"type":"string","allOf":5})), "/properties/p"),
            (o(json!({"anyOf":[]})), "/properties/p"),
            // An array node as an `allOf` member, and an object member.
            (
                o(json!({"allOf":[{"items":{"type":"string"}}]})),
                "/properties/p/allOf/0",
            ),
            (
                o(json!({"allOf":[{"type":"object","additionalProperties":false}]})),
                "/properties/p/allOf/0",
            ),
            // A nested `$ref` inside an `allOf` member's own `allOf`.
            (
                json!({"type":"object","additionalProperties":false,"properties":{"p":{"allOf":[{"allOf":[{"$ref":"#/$defs/M"}]}]}},
                "$defs":{"M":{"type":"string"}}}),
                "/properties/p/allOf/0/allOf/0",
            ),
            // A `$ref` that is not a whole entry, and a `$ref` under a non-object root.
            (
                json!({"type":"object","additionalProperties":false,"properties":{"p":{"$ref":"#/$defs/M/properties/x"}},
                "$defs":{"M":{"type":"object","additionalProperties":false,"properties":{"x":{"type":"string"}}}}}),
                "/properties/p",
            ),
            (
                json!({"type":"array","items":{"$ref":"#/$defs/M"}}),
                "/items",
            ),
            // A bad kept entry, and a bad node inside it.
            (
                json!({"type":"object","additionalProperties":false,"$defs":{"M":{"type":"object"}}}),
                "/$defs/M",
            ),
            (
                json!({"type":"object","additionalProperties":false,"$defs":{"a/b":{"type":"object","additionalProperties":false,
                "properties":{"q":{"type":"object"}}}}}),
                "/$defs/a~1b/properties/q",
            ),
            // A property name is escaped in the pointer.
            (
                json!({"type":"object","additionalProperties":false,"properties":{"a/b":{"type":"object"}}}),
                "/properties/a~1b",
            ),
        ] {
            assert_eq!(bad(s.clone()), ("internal", ptr.into()), "{s}");
        }
    }
    #[test]
    fn check_names_the_error_list_keyword_unevaluated_properties_first() {
        // The flag beside `anyOf` gives `unevaluatedProperties`, not `internal`, also in a
        // property and in a kept entry.
        assert_eq!(
            bad(
                json!({"type":"object","additionalProperties":false,"properties":{
                "p":{"anyOf":[{"type":"string"}],"unevaluatedProperties":false}}})
            ),
            ("unevaluatedProperties", "/properties/p".into())
        );
    }
}
