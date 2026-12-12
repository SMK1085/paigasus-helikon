//! Step 0 of the closed-schema transform: check the input (R2.4 step 0, R2.5).
//!
//! The walk starts at the root and follows only the subschema positions: the values of
//! `properties`, `items` in the schema form, the members of `allOf`, `anyOf` and `oneOf`,
//! and `$ref` targets. It never walks the values of `const`, `enum`, `default` and
//! `examples`, and it does not walk an unreferenced `$defs` entry.
//!
//! Besides the R2.5 errors, the walk gives the error `schema` for a value that is not a schema
//! (not an object and not a boolean) at a subschema position, for an `allOf`, `anyOf` or `oneOf`
//! that is empty or not an array, and for a malformed `properties` (not an object), `required`
//! (not an array of strings) or `type` (not a type name or an array of type names). The error is
//! at the node that holds the keyword. Step 9 would otherwise find these forms in the output and
//! give the error `internal`, which names a bug.
//!
//! The walk also gives the error `size` at a node that is deeper than `MAX_DEPTH` on the walk
//! path. The later steps recurse on the input too, so the bound keeps a long `$ref` chain from
//! overflowing the stack.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::error::{
    UnsupportedSchema, MAX_DEPTH, REMEDY_COMPOSITION, REMEDY_CONDITION, REMEDY_CONSTRAINT,
    REMEDY_MAP, REMEDY_NEVER, REMEDY_PROPERTY_NAMES, REMEDY_RECURSION, REMEDY_SCALAR_TAG,
    REMEDY_SIZE, REMEDY_STRUCT, REMEDY_TUPLE,
};
use super::node::TypeSet;

/// Keywords that give an error with any value, and their remedies.
const ANY_VALUE: [(&str, &str); 13] = [
    ("patternProperties", REMEDY_MAP),
    ("propertyNames", REMEDY_PROPERTY_NAMES),
    ("prefixItems", REMEDY_TUPLE),
    ("additionalItems", REMEDY_TUPLE),
    ("unevaluatedItems", REMEDY_TUPLE),
    ("contains", REMEDY_CONSTRAINT),
    ("minContains", REMEDY_CONSTRAINT),
    ("maxContains", REMEDY_CONSTRAINT),
    ("dependentRequired", REMEDY_CONSTRAINT),
    ("dependentSchemas", REMEDY_CONSTRAINT),
    ("dependencies", REMEDY_CONSTRAINT),
    ("minProperties", REMEDY_CONSTRAINT),
    ("maxProperties", REMEDY_CONSTRAINT),
];

/// Identity keywords that give the error `$ref` in every node.
const IDENTITY: [&str; 3] = ["$anchor", "$dynamicRef", "$recursiveRef"];

/// Check the input schema for the errors that it shows directly (R2.4 step 0).
///
/// # Errors
///
/// Returns the first [`UnsupportedSchema`] that the walk finds. The walk order is fixed, so the
/// same input always gives the same error.
pub(super) fn check_input(root: &Value) -> Result<(), UnsupportedSchema> {
    let mut walker = Walker {
        root,
        draft07: is_draft07(root),
        // The root (`#`) is on the stack, so a `$ref` to `#` is recursive.
        stack: vec![String::new()],
        done: BTreeSet::new(),
        depth: 0,
    };
    walker.walk(root, "")
}

/// Return `true` when the root `$schema` names draft 07 or older. In these drafts the
/// keywords beside `$ref` have no effect.
pub(super) fn is_draft07(root: &Value) -> bool {
    root.get("$schema")
        .and_then(Value::as_str)
        .is_some_and(|s| {
            ["draft-04", "draft-06", "draft-07"]
                .iter()
                .any(|d| s.contains(d))
        })
}

/// Escape one reference token (RFC 6901): `~` becomes `~0` and `/` becomes `~1`.
pub(super) fn escape(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

/// Decode a local `$ref` into a normalized RFC 6901 pointer, for example `#/$defs/My%20Type`
/// into `/$defs/My Type`. The root `#` gives the empty pointer.
///
/// Return `None` for a ref that is not local (no leading `#`), a plain-name fragment, an
/// invalid `%XX` escape or an invalid `~` escape.
pub(super) fn decode_fragment(raw: &str) -> Option<String> {
    let decoded = percent_decode(raw.strip_prefix('#')?)?;
    if decoded.is_empty() {
        return Some(String::new());
    }
    let mut out = String::with_capacity(decoded.len());
    for token in decoded.strip_prefix('/')?.split('/') {
        out.push('/');
        out.push_str(&escape(&unescape(token)?));
    }
    Some(out)
}

/// Decode `%XX` escapes in a URI fragment. Return `None` for an invalid escape.
fn percent_decode(f: &str) -> Option<String> {
    let b = f.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = f.get(i + 1..i + 3)?;
            // `from_str_radix` accepts a leading sign (`%+1`), so check the two digits first.
            if !hex.bytes().all(|d| d.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Undo [`escape`] for one reference token. Return `None` for a `~` that is not `~0` or `~1`.
pub(super) fn unescape(token: &str) -> Option<String> {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars();
    while let Some(c) = chars.next() {
        if c == '~' {
            match chars.next()? {
                '0' => out.push('~'),
                '1' => out.push('/'),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// Find the value at a normalized pointer. Return `None` when it does not resolve.
pub(super) fn resolve<'a>(root: &'a Value, pointer: &str) -> Option<&'a Value> {
    if pointer.is_empty() {
        return Some(root);
    }
    let mut cur = root;
    for token in pointer.strip_prefix('/')?.split('/') {
        let token = unescape(token)?;
        cur = match cur {
            Value::Object(m) => m.get(&token)?,
            Value::Array(a) => {
                let valid = !token.is_empty()
                    && token.bytes().all(|b| b.is_ascii_digit())
                    && (token == "0" || !token.starts_with('0'));
                if !valid {
                    return None;
                }
                a.get(token.parse::<usize>().ok()?)?
            }
            _ => return None,
        };
    }
    Some(cur)
}

/// The members of the array keyword `key`, or no members.
fn parts<'a>(m: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    m.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The state of one step 0 walk.
struct Walker<'a> {
    root: &'a Value,
    draft07: bool,
    /// The expanded `$ref` targets on the current path, with the root first.
    stack: Vec<String>,
    /// The targets that a walk finished without an error. Such a target reaches no cycle,
    /// so a second walk of it gives no error either.
    done: BTreeSet<String>,
    /// The depth of the current node on the walk path, with the root at 1 ([`MAX_DEPTH`]).
    depth: usize,
}

impl<'a> Walker<'a> {
    /// Walk the node at `ptr`. A path deeper than [`MAX_DEPTH`] gives `size` at that node.
    fn walk(&mut self, node: &'a Value, ptr: &str) -> Result<(), UnsupportedSchema> {
        if self.depth >= MAX_DEPTH {
            return Err(UnsupportedSchema::new("size", ptr, REMEDY_SIZE));
        }
        self.depth += 1;
        let r = self.node(node, ptr);
        self.depth -= 1;
        r
    }

    /// The checks of one node and the walk of its subschemas.
    fn node(&mut self, node: &'a Value, ptr: &str) -> Result<(), UnsupportedSchema> {
        let m = match node {
            Value::Object(m) => m,
            Value::Bool(_) => return Ok(()),
            // A value that is not a schema (for example `5`) at a schema position.
            _ => return Err(UnsupportedSchema::new("schema", ptr, REMEDY_NEVER)),
        };
        if self.draft07 && m.contains_key("$ref") {
            return self.follow(m, ptr);
        }
        self.check_keywords(m, ptr)?;
        if let Some(props) = m.get("properties").and_then(Value::as_object) {
            for (name, v) in props {
                self.walk(v, &format!("{ptr}/properties/{}", escape(name)))?;
            }
        }
        if let Some(items) = m.get("items").filter(|v| !v.is_array()) {
            self.walk(items, &format!("{ptr}/items"))?;
        }
        for kw in ["allOf", "anyOf", "oneOf"] {
            for (i, v) in parts(m, kw).iter().enumerate() {
                self.walk(v, &format!("{ptr}/{kw}/{i}"))?;
            }
        }
        if m.contains_key("$ref") {
            self.follow(m, ptr)?;
        }
        Ok(())
    }

    /// Check the own keywords of one node, in key order.
    fn check_keywords(&self, m: &Map<String, Value>, ptr: &str) -> Result<(), UnsupportedSchema> {
        for (k, v) in m {
            let hit: Option<(&'static str, &'static str)> = match k.as_str() {
                "$id" if !ptr.is_empty() => Some(("$ref", REMEDY_RECURSION)),
                k if IDENTITY.contains(&k) => Some(("$ref", REMEDY_RECURSION)),
                "additionalProperties" if v != &Value::Bool(false) => {
                    Some(("additionalProperties", REMEDY_MAP))
                }
                "unevaluatedProperties" if v != &Value::Bool(false) => {
                    Some(("unevaluatedProperties", REMEDY_STRUCT))
                }
                "items" if v.is_array() => Some(("items", REMEDY_TUPLE)),
                // JSON Schema requires at least one member (`minItems: 1`).
                "allOf" | "anyOf" | "oneOf" if v.as_array().is_none_or(Vec::is_empty) => {
                    Some(("schema", REMEDY_COMPOSITION))
                }
                // A malformed value of a keyword that the transform reads.
                "properties" if !v.is_object() => Some(("schema", REMEDY_NEVER)),
                "required" if !v.as_array().is_some_and(|r| r.iter().all(Value::is_string)) => {
                    Some(("schema", REMEDY_NEVER))
                }
                "type" if TypeSet::parse(v).is_none() => Some(("schema", REMEDY_NEVER)),
                "const" if is_complex(v) => Some(("const", REMEDY_SCALAR_TAG)),
                "enum" if parts(m, "enum").iter().any(is_complex) => {
                    Some(("enum", REMEDY_SCALAR_TAG))
                }
                "then" if self.has_object_keyword(v, &mut BTreeSet::new()) => {
                    Some(("then", REMEDY_CONDITION))
                }
                "else" if self.has_object_keyword(v, &mut BTreeSet::new()) => {
                    Some(("else", REMEDY_CONDITION))
                }
                k => ANY_VALUE.iter().find(|(kw, _)| *kw == k).copied(),
            };
            if let Some((keyword, remedy)) = hit {
                return Err(UnsupportedSchema::new(keyword, ptr, remedy));
            }
        }
        Ok(())
    }

    /// Expand the `$ref` of the node at `ptr`.
    fn follow(&mut self, m: &Map<String, Value>, ptr: &str) -> Result<(), UnsupportedSchema> {
        let err = || UnsupportedSchema::new("$ref", ptr, REMEDY_RECURSION);
        let target = m
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(decode_fragment)
            .ok_or_else(err)?;
        let node = resolve(self.root, &target).ok_or_else(err)?;
        if self.stack.contains(&target) {
            return Err(err());
        }
        if self.done.contains(&target) {
            return Ok(());
        }
        self.stack.push(target.clone());
        self.walk(node, &target)?;
        self.stack.pop();
        self.done.insert(target);
        Ok(())
    }

    /// Return `true` when the subtree of `v` has an object keyword. Used only for `then` and
    /// `else`: the walk reports no other error inside them.
    fn has_object_keyword(&self, v: &Value, seen: &mut BTreeSet<String>) -> bool {
        let Some(m) = v.as_object() else {
            return false;
        };
        let target = m
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(decode_fragment);
        let mut ref_target = || {
            target
                .clone()
                .filter(|t| seen.insert(t.clone()))
                .and_then(|t| resolve(self.root, &t))
        };
        if self.draft07 && m.contains_key("$ref") {
            return ref_target().is_some_and(|t| self.has_object_keyword(t, seen));
        }
        let typed_object = match m.get("type") {
            Some(Value::String(t)) => t == "object",
            Some(Value::Array(ts)) => ts.iter().any(|t| t == "object"),
            _ => false,
        };
        if typed_object
            || ["properties", "required", "additionalProperties"]
                .iter()
                .any(|k| m.contains_key(*k))
        {
            return true;
        }
        if let Some(t) = ref_target() {
            if self.has_object_keyword(t, seen) {
                return true;
            }
        }
        let items: &[Value] = match m.get("items") {
            Some(Value::Array(a)) => a,
            Some(one) => std::slice::from_ref(one),
            None => &[],
        };
        let mut children = items
            .iter()
            .chain(["then", "else"].iter().filter_map(|k| m.get(*k)))
            .chain(["allOf", "anyOf", "oneOf"].iter().flat_map(|k| parts(m, k)));
        children.any(|c| self.has_object_keyword(c, seen))
    }
}

/// Return `true` for an object or array value.
fn is_complex(v: &Value) -> bool {
    v.is_object() || v.is_array()
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::error::MAX_DEPTH;
    use super::*;
    use serde_json::json;

    fn err(s: Value) -> (&'static str, String) {
        let e = check_input(&s).unwrap_err();
        (e.keyword, e.pointer)
    }

    #[test]
    fn step0_map_additional_properties_schema() {
        let s = json!({"type":"object","properties":{"m":{"type":"object","additionalProperties":{"type":"integer"}}}});
        assert_eq!(err(s), ("additionalProperties", "/properties/m".into()));
    }
    #[test]
    fn step0_additional_properties_true() {
        assert_eq!(
            err(json!({"type":"object","additionalProperties":true})),
            ("additionalProperties", "#".into())
        );
    }
    #[test]
    fn step0_forbidden_keywords_give_their_keyword() {
        for (kw, val) in [
            ("patternProperties", json!({"^a":{}})),
            ("propertyNames", json!({"pattern":"^a"})),
            ("prefixItems", json!([{}])),
            ("additionalItems", json!({})),
            ("unevaluatedItems", json!(false)),
            ("contains", json!({})),
            ("minContains", json!(1)),
            ("maxContains", json!(2)),
            ("dependentRequired", json!({"a":["b"]})),
            ("dependentSchemas", json!({"a":{}})),
            ("dependencies", json!({"a":["b"]})),
            ("minProperties", json!(1)),
            ("maxProperties", json!(2)),
            ("items", json!([{"type":"string"}])),
            ("unevaluatedProperties", json!({"type":"string"})),
        ] {
            let s = json!({"type":"object","properties":{"p":{kw: val}}});
            assert_eq!(err(s), (kw, "/properties/p".into()), "{kw}");
        }
    }
    #[test]
    fn step0_non_schema_value_gives_schema() {
        assert_eq!(err(json!({"allOf":[5]})), ("schema", "/allOf/0".into()));
        assert_eq!(
            err(json!({"type":"object","properties":{"a":5}})),
            ("schema", "/properties/a".into())
        );
        assert_eq!(err(json!({"items":"x"})), ("schema", "/items".into()));
        assert_eq!(err(json!({"anyOf":[null]})), ("schema", "/anyOf/0".into()));
        assert_eq!(err(json!(5)), ("schema", "#".into()));
        let e = check_input(&json!({"allOf":[5]})).unwrap_err();
        assert_eq!(e.remedy, REMEDY_NEVER);
        // A boolean is a schema.
        assert!(check_input(&json!({"properties":{"a":true,"b":false},"items":true})).is_ok());
    }
    #[test]
    fn step0_empty_composition_gives_schema() {
        for kw in ["allOf", "anyOf", "oneOf"] {
            let s = json!({"type":"object","properties":{"p":{kw: []}}});
            let e = check_input(&s).unwrap_err();
            assert_eq!(
                (e.keyword, e.pointer.as_str(), e.remedy),
                ("schema", "/properties/p", REMEDY_COMPOSITION),
                "{kw}"
            );
        }
    }
    #[test]
    fn step0_malformed_keyword_value_gives_schema() {
        // A composition that is not an array.
        for kw in ["allOf", "anyOf", "oneOf"] {
            let s = json!({"type":"object","properties":{"p":{"type":"string", kw: 5}}});
            let e = check_input(&s).unwrap_err();
            assert_eq!(
                (e.keyword, e.pointer.as_str(), e.remedy),
                ("schema", "/properties/p", REMEDY_COMPOSITION),
                "{kw}"
            );
        }
        // `properties` that is not an object, `required` that is not an array of strings, and a
        // `type` that is not a type name or an array of type names.
        for p in [
            json!({"properties":5}),
            json!({"type":"object","required":"a"}),
            json!({"type":"object","required":[1]}),
            json!({"type":5}),
            json!({"type":"text"}),
            json!({"type":["string",null]}),
        ] {
            let s = json!({"type":"object","properties":{"p":p}});
            let e = check_input(&s).unwrap_err();
            assert_eq!(
                (e.keyword, e.pointer.as_str(), e.remedy),
                ("schema", "/properties/p", REMEDY_NEVER),
                "{s}"
            );
        }
        // The valid forms stay accepted: an empty `type` array is `Never` (step 1).
        assert!(check_input(
            &json!({"type":["object","null"],"required":[],"properties":{},
            "allOf":[{"type":"object"}],"anyOf":[true],"oneOf":[false]})
        )
        .is_ok());
        assert!(check_input(&json!({"type":[]})).is_ok());
    }
    #[test]
    fn step0_unevaluated_properties_false_is_accepted() {
        assert!(check_input(&json!({"type":"object","unevaluatedProperties":false})).is_ok());
    }
    #[test]
    fn step0_complex_const_and_enum() {
        assert_eq!(
            err(json!({"properties":{"c":{"const":{"a":1}}}})),
            ("const", "/properties/c".into())
        );
        assert_eq!(err(json!({"enum":[[1]]})), ("enum", "#".into()));
        assert!(
            check_input(&json!({"enum":["a",null,1],"properties":{"k":{"const":"x"}}})).is_ok()
        );
    }
    #[test]
    fn step0_then_else_with_object_keyword() {
        assert_eq!(
            err(json!({"if":{"type":"string"},"then":{"properties":{"a":{}}}})),
            ("then", "#".into())
        );
        assert_eq!(
            err(json!({"if":{"type":"string"},"else":{"required":["a"]}})),
            ("else", "#".into())
        );
        assert!(check_input(&json!({"if":{"type":"string"},"then":{"minLength":1}})).is_ok());
    }
    #[test]
    fn step0_identity_keywords_give_ref() {
        assert_eq!(
            err(json!({"properties":{"a":{"$id":"x","type":"string"}}})),
            ("$ref", "/properties/a".into())
        );
        for kw in ["$anchor", "$dynamicRef", "$recursiveRef"] {
            assert_eq!(
                err(json!({"properties":{"a":{kw:"x"}}})),
                ("$ref", "/properties/a".into()),
                "{kw}"
            );
        }
        assert!(check_input(&json!({"$id":"urn:root","type":"string"})).is_ok());
    }
    #[test]
    fn step0_non_local_and_dangling_refs() {
        assert_eq!(
            err(json!({"$ref":"https://x.test/s.json"})),
            ("$ref", "#".into())
        );
        assert_eq!(
            err(json!({"properties":{"a":{"$ref":"#/$defs/Missing"}}})),
            ("$ref", "/properties/a".into())
        );
    }
    #[test]
    fn step0_ref_to_root_is_recursive() {
        assert_eq!(
            err(json!({"type":"object","properties":{"n":{"$ref":"#"}}})),
            ("$ref", "/properties/n".into())
        );
    }
    #[test]
    fn step0_recursion_through_two_definitions() {
        let s = json!({"type":"object","properties":{"x":{"$ref":"#/$defs/A"}},"$defs":{
            "A":{"type":"object","properties":{"b":{"$ref":"#/$defs/B"}}},
            "B":{"type":"object","properties":{"a":{"$ref":"#/$defs/A"}}}}});
        assert_eq!(err(s), ("$ref", "/$defs/B/properties/a".into()));
    }
    #[test]
    fn step0_shared_definition_twice_is_not_a_cycle() {
        let s = json!({"type":"object","properties":{"x":{"$ref":"#/$defs/M"},"y":{"$ref":"#/$defs/M"}},
            "$defs":{"M":{"type":"object","properties":{"v":{"type":"string"}}}}});
        assert!(check_input(&s).is_ok());
    }
    #[test]
    fn step0_unreferenced_def_with_map_is_ignored() {
        let s =
            json!({"type":"object","$defs":{"Bad":{"additionalProperties":{"type":"integer"}}}});
        assert!(check_input(&s).is_ok());
    }
    #[test]
    fn step0_walks_into_ref_targets() {
        let s = json!({"type":"object","properties":{"x":{"$ref":"#/$defs/Bad"}},"$defs":{"Bad":{"patternProperties":{"^a":{}}}}});
        assert_eq!(err(s), ("patternProperties", "/$defs/Bad".into()));
    }
    #[test]
    fn step0_does_not_walk_values_or_names() {
        let s = json!({"type":"object","properties":{
            "$ref":{"type":"string"},"patternProperties":{"type":"string"},
            "d":{"type":"object","default":{"additionalProperties":true},"examples":[{"$ref":"x"}]}}});
        assert!(check_input(&s).is_ok());
    }
    #[test]
    fn step0_ref_fragment_is_decoded() {
        let s = json!({"type":"object","properties":{"a":{"$ref":"#/$defs/a~1b"},"b":{"$ref":"#/$defs/My%20Type"}},
            "$defs":{"a/b":{"type":"string"},"My Type":{"type":"string"}}});
        assert!(check_input(&s).is_ok());
    }
    #[test]
    fn step0_draft07_ignores_keywords_beside_ref() {
        let s = json!({"$schema":"http://json-schema.org/draft-07/schema#","type":"object",
            "properties":{"a":{"$ref":"#/definitions/A","patternProperties":{"^x":{}}}},
            "definitions":{"A":{"type":"string"}}});
        assert!(check_input(&s).is_ok());
    }
    #[test]
    fn error_pointer_escapes_names() {
        assert_eq!(
            err(json!({"properties":{"a/b~c":{"patternProperties":{}}}})),
            ("patternProperties", "/properties/a~1b~0c".into())
        );
        let s = json!({"type":"object","properties":{"x":{"$ref":"#/$defs/My%20Type"}},"$defs":{"My Type":{"propertyNames":{}}}});
        assert_eq!(err(s), ("propertyNames", "/$defs/My Type".into()));
    }
    #[test]
    fn escape_follows_rfc_6901() {
        assert_eq!(escape("a/b~c d"), "a~1b~0c d");
        assert_eq!(escape("~1"), "~01");
    }
    #[test]
    fn decode_fragment_normalizes_local_refs() {
        assert_eq!(decode_fragment("#").as_deref(), Some(""));
        assert_eq!(
            decode_fragment("#/$defs/My%20Type").as_deref(),
            Some("/$defs/My Type")
        );
        assert_eq!(
            decode_fragment("#/$defs/a%7E1b").as_deref(),
            Some("/$defs/a~1b")
        );
        assert_eq!(decode_fragment("#/$defs/a~2b"), None);
        assert_eq!(decode_fragment("#/$defs/%zz"), None);
        // `from_str_radix` accepts a sign, so a sign must not pass as a hex digit.
        assert_eq!(decode_fragment("#/$defs/%+1"), None);
        assert_eq!(decode_fragment("#/$defs/%-1"), None);
        assert_eq!(decode_fragment("#Anchor"), None);
        assert_eq!(decode_fragment("s.json#/a"), None);
    }
    #[test]
    fn step0_ref_into_array_index_resolves() {
        let s = json!({"anyOf":[{"type":"string"},{"$ref":"#/anyOf/0"}]});
        assert!(check_input(&s).is_ok());
        assert_eq!(
            err(json!({"anyOf":[{"$ref":"#/anyOf/01"}]})),
            ("$ref", "/anyOf/0".into())
        );
    }
    #[test]
    fn step0_then_with_ref_to_object_is_an_error() {
        let s = json!({"if":{"type":"string"},"then":{"$ref":"#/$defs/O"},"$defs":{"O":{"type":"object"}}});
        assert_eq!(err(s), ("then", "#".into()));
    }
    #[test]
    fn step0_draft04_and_draft06_are_detected() {
        for v in [
            "http://json-schema.org/draft-04/schema#",
            "http://json-schema.org/draft-06/schema#",
        ] {
            assert!(is_draft07(&json!({"$schema": v})), "{v}");
        }
        assert!(!is_draft07(
            &json!({"$schema":"https://json-schema.org/draft/2020-12/schema"})
        ));
        assert!(!is_draft07(&json!({"properties":{}})));
    }
    #[test]
    fn step0_2020_checks_keywords_beside_ref() {
        let s = json!({"type":"object",
            "properties":{"a":{"$ref":"#/$defs/A","patternProperties":{"^x":{}}}},
            "$defs":{"A":{"type":"string"}}});
        assert_eq!(err(s), ("patternProperties", "/properties/a".into()));
    }
    #[test]
    fn step0_diamond_of_shared_definitions_finishes() {
        // Each definition refers to the next one two times. Without a cache the walk
        // would expand 2^40 nodes.
        let mut defs = serde_json::Map::new();
        for i in 0..40 {
            let next = format!("#/$defs/D{}", i + 1);
            defs.insert(
                format!("D{i}"),
                json!({"type":"object","properties":{"a":{"$ref":next},"b":{"$ref":next}}}),
            );
        }
        defs.insert("D40".into(), json!({"type":"string"}));
        let s = json!({"type":"object","properties":{"x":{"$ref":"#/$defs/D0"}},"$defs":defs});
        assert!(check_input(&s).is_ok());
    }

    /// A root with the property `r` and a chain of `n` plain alias entries: `D0` refers to `D1`,
    /// and so on, and `Dn` is a string. The step 0 walk of `Dk` is at depth `k + 3`.
    pub(in crate::translate::native_schema) fn alias_chain(n: usize) -> Value {
        let mut defs = serde_json::Map::new();
        for i in 0..n {
            defs.insert(
                format!("D{i}"),
                json!({ "$ref": format!("#/$defs/D{}", i + 1) }),
            );
        }
        defs.insert(format!("D{n}"), json!({"type":"string"}));
        json!({"type":"object","properties":{"r":{"$ref":"#/$defs/D0"}},"$defs":defs})
    }
    #[test]
    fn step0_long_alias_chain_gives_size_error_and_no_stack_overflow() {
        // Without the bound, each alias adds walk frames until the stack overflows.
        assert_eq!(
            err(alias_chain(20_000)),
            ("size", format!("/$defs/D{}", MAX_DEPTH - 2))
        );
    }
    #[test]
    fn step0_alias_chain_at_the_depth_bound_passes() {
        assert!(check_input(&alias_chain(MAX_DEPTH - 3)).is_ok());
        assert_eq!(
            err(alias_chain(MAX_DEPTH - 2)),
            ("size", format!("/$defs/D{}", MAX_DEPTH - 2))
        );
    }
}
