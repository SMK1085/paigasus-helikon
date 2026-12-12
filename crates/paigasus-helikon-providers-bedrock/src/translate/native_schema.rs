//! Schema transform for Bedrock native structured output (`outputConfig.textFormat`).
//!
//! Copied from crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs (SMA-848). Check a fix in one copy against the other.
//!
//! Native structured output rejects every open object. The transform rewrites a raw JSON schema
//! into an equivalent closed schema, or gives an early error before any request is sent. Its
//! steps (spec R2.4):
//!
//! 0. Check the input: the forbidden keywords, a complex `const` or `enum`, and each `$ref` that
//!    is not local, does not resolve or is recursive.
//! 1. Normalize keywords: remove the limits that the API does not accept, rename `oneOf` to
//!    `anyOf`, and mark the nodes that accept any value (`Any`) or no value (`Never`).
//! 2. Keep a plain `$ref` to a root entry where the API accepts it, and inline every other `$ref`.
//! 3. Merge `allOf` into one node.
//! 4. Merge a ref composition (steps 2 and 3 together).
//! 5. Distribute a flattened node into its `anyOf` branches, and remove the branches that accept
//!    no value. Steps 3 and 5 run to a fixpoint.
//! 6. Keep only `$schema`, `title`, `description` and `default` beside `anyOf`.
//! 7. Add `type: "object"` to each node with object keywords.
//! 8. Close every object with `additionalProperties: false`, and check `required`.
//! 9. Check that the result is in the subset that the API accepts.
//!
//! The error keywords (spec R2.5) are `additionalProperties`, `patternProperties`,
//! `propertyNames`, `unevaluatedProperties`, `const` / `enum`, `$ref`, `size`, the tuple keywords
//! (`prefixItems`, `items` as an array, `additionalItems`, `unevaluatedItems`), `contains`,
//! `minContains`, `maxContains`, the dependency keywords, `minProperties`, `maxProperties`,
//! `then` / `else`, `schema`, `required`, `allOf` / `anyOf` and `internal`. Each error message
//! starts with [`error::ERROR_PREFIX`].

mod check;
mod close;
#[cfg(test)]
pub(crate) mod corpus;
mod distribute;
#[cfg(test)]
pub(crate) mod equiv;
mod error;
mod input;
mod merge;
mod node;
mod pipeline;
mod refs;

use serde_json::Value;

pub(crate) use error::UnsupportedSchema;
#[cfg(test)]
pub(crate) use error::ERROR_PREFIX;
pub(crate) use pipeline::NativeSchema;

/// The stack size of the thread that runs the transform, in bytes: 8 MiB.
///
/// The stack budget of the transform ([`error::STACK_BUDGET`]) is measured against this thread,
/// not against the thread of the caller. The caller can be the Windows main thread (1 MiB) or a
/// current-thread Tokio runtime, and a deep schema would overflow that stack. A stack overflow
/// aborts the process, so the error `size` would never come.
const TRANSFORM_STACK_SIZE: usize = 8 << 20;

/// Rewrite a raw JSON schema into the closed form that native structured output accepts.
///
/// The transform runs on a scoped thread with a stack of [`TRANSFORM_STACK_SIZE`], so the stack
/// of the caller's thread does not decide whether a deep schema overflows. A panic on that thread
/// is raised again on the caller's thread. When the thread cannot start, the function returns the
/// error `thread` and does not run the transform on the caller's thread, because the stack of that
/// thread can be too small for the budget. The request is then not sent. The own thread covers the transform only: the caller still drops and serializes the result on its
/// own thread, and these `serde` recursions use small frames for each level.
///
/// # Errors
///
/// Returns [`UnsupportedSchema`] for a schema that has no closed form. Its message starts with
/// [`error::ERROR_PREFIX`].
pub(crate) fn native_output_schema(schema: &Value) -> Result<NativeSchema, UnsupportedSchema> {
    std::thread::scope(|scope| {
        let spawned = std::thread::Builder::new()
            .name("helikon-native-schema".into())
            .stack_size(TRANSFORM_STACK_SIZE)
            .spawn_scoped(scope, || pipeline::transform(schema));
        match spawned {
            Ok(handle) => handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            Err(_) => Err(thread_error()),
        }
    })
}

/// The error when the transform thread cannot start.
fn thread_error() -> UnsupportedSchema {
    UnsupportedSchema::new("thread", "", error::REMEDY_THREAD)
}

#[cfg(test)]
mod tests {
    use super::native_output_schema;

    #[test]
    fn a_thread_that_cannot_start_gives_the_thread_error_at_the_root() {
        let text = super::thread_error().to_string();
        assert!(text.starts_with(super::ERROR_PREFIX), "{text}");
        assert!(text.contains("`thread` at #."), "{text}");
        assert!(text.ends_with(super::error::REMEDY_THREAD), "{text}");
    }
    use super::pipeline::t;
    use serde_json::{json, Value};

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
    #[test]
    fn native_schema_adds_additional_properties_false_to_object_nodes() {
        assert_eq!(
            t(&json!({"type":"object"})).schema,
            json!({"type":"object","additionalProperties":false})
        );
        // The type set is written in a fixed order.
        assert_eq!(
            t(&json!({"type":["object","null"]})).schema,
            json!({"type":["null","object"],"additionalProperties":false})
        );
        // Step 7 adds `type: "object"`.
        assert_eq!(
            t(&json!({"properties":{"a":{"type":"string"}}})).schema,
            json!({"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false})
        );
        assert_eq!(
            t(&json!({"type":"string"})).schema,
            json!({"type":"string"})
        );
    }

    #[test]
    fn native_schema_renames_one_of_to_any_of() {
        assert_eq!(
            t(&json!({"oneOf":[{"type":"string"},{"type":"integer"}]})).schema,
            json!({"anyOf":[{"type":"string"},{"type":"integer"}]})
        );
    }

    #[test]
    fn native_schema_removes_numeric_limits() {
        assert_eq!(
            t(
                &json!({"type":"number","minimum":0,"maximum":9,"exclusiveMinimum":0,"exclusiveMaximum":9,"multipleOf":2})
            ).schema,
            json!({"type":"number"})
        );
    }

    #[test]
    fn native_schema_removes_max_items_and_unique_items() {
        assert_eq!(
            t(&json!({"type":"array","maxItems":3,"uniqueItems":true})).schema,
            json!({"type":"array"})
        );
    }

    #[test]
    fn native_schema_removes_min_items_above_one_keeps_zero_and_one() {
        for (n, kept) in [(0, true), (1, true), (2, false)] {
            let out = t(&json!({"type":"array","minItems":n})).schema;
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
            t(&json!({"type":"string","not":{"const":"x"},"if":{},"then":{},"else":{}})).schema,
            json!({"type":"string"})
        );
    }

    #[test]
    fn native_schema_keeps_other_keywords() {
        let s = json!({"$schema":"https://json-schema.org/draft/2020-12/schema","title":"T","description":"d","type":"string","enum":["a","b"],"const":"a","format":"date","pattern":"^a","minLength":1,"maxLength":5,"default":"a","examples":["a"]});
        // Step 1 removes `$schema`; every other keyword stays.
        let mut expected = s.clone();
        expected.as_object_mut().unwrap().remove("$schema");
        assert_eq!(t(&s).schema, expected);
        // `required` names `a`, which `properties` does not declare. The object is
        // unsatisfiable at the root, so step 8 gives the error `required`.
        let e = native_output_schema(&json!({"type":"object","required":["a"]})).unwrap_err();
        assert_eq!((e.keyword, e.pointer.as_str()), ("required", "#"));
    }

    #[test]
    fn native_schema_closes_object_when_required_names_are_declared() {
        assert_eq!(
            t(&json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a"]}))
                .schema,
            json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a"],"additionalProperties":false})
        );
        let e = native_output_schema(
            &json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a","b"]}),
        )
        .unwrap_err();
        assert_eq!((e.keyword, e.pointer.as_str()), ("required", "#"));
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
        // Step 3 merges the `allOf` member, step 5 distributes the root into the one
        // branch, step 2 removes the unreferenced entries, and step 8 closes every object.
        let nested = json!({"type":"object","properties":{"n":{"type":"number"}},"additionalProperties":false});
        let expected = json!({"anyOf":[{
            "type":"object",
            "properties":{
                "a":nested,
                "b":{"type":"array","items":{"type":"object","properties":{"n":{"type":"integer"}},"additionalProperties":false}},
                "n":{"type":"number"}
            },
            "additionalProperties":false
        }]});
        assert_eq!(t(&input).schema, expected);
    }

    #[test]
    fn native_schema_keeps_property_names_and_values_that_match_keywords() {
        let input = json!({"type":"object","properties":{"minimum":{"type":"number"},"not":{"type":"string"},"if":{"type":"boolean"}},"default":{"minimum":5,"not":1},"examples":[{"maximum":2}]});
        let mut expected = input.clone();
        expected["additionalProperties"] = json!(false);
        assert_eq!(t(&input).schema, expected);
    }

    #[test]
    fn native_schema_schemars_unit_enum_with_docs() {
        let mut expected = kind();
        let m = expected.as_object_mut().unwrap();
        m.remove("$schema");
        let one = m.remove("oneOf").unwrap();
        m.insert("anyOf".to_owned(), one);
        assert_eq!(t(&kind()).schema, expected);
    }

    #[test]
    fn native_schema_schemars_option_enum() {
        // The root is not `type: "object"`, so step 2 inlines the `$ref` and removes `$defs`.
        let mut kind = kind();
        let m = kind.as_object_mut().unwrap();
        m.remove("$schema");
        m.remove("title");
        let one = m.remove("oneOf").unwrap();
        m.insert("anyOf".to_owned(), one);
        let expected = json!({"title":"Nullable_Kind","anyOf":[kind,{"type":"null"}]});
        assert_eq!(t(&option_kind()).schema, expected);
    }

    #[test]
    fn native_schema_schemars_option_struct() {
        // The root is not `type: "object"`, so step 2 inlines the `$ref` and removes `$defs`.
        let mut money = option_money()["$defs"]["Money"].clone();
        money["additionalProperties"] = json!(false);
        let expected = json!({"title":"Nullable_Money","anyOf":[money,{"type":"null"}]});
        assert_eq!(t(&option_money()).schema, expected);
    }

    #[test]
    fn native_schema_schemars_u32_fields() {
        // The `tags` map has no closed form.
        let e = native_output_schema(&transaction()).unwrap_err();
        assert_eq!(
            (e.keyword, e.pointer.as_str()),
            ("additionalProperties", "/properties/tags")
        );
        let mut input = transaction();
        input["properties"].as_object_mut().unwrap().remove("tags");
        input["required"] = json!(["count"]);
        let out = t(&input).schema;
        assert_eq!(
            out["properties"]["count"],
            json!({"type":"integer","format":"uint32"})
        );
        assert_eq!(out["additionalProperties"], json!(false));
        assert_eq!(out["$defs"]["Money"]["additionalProperties"], json!(false));
    }

    #[test]
    fn definitions_keyword_also_handled() {
        // A `$ref` in `allOf` is merged, so the entries are inlined and removed.
        let out = t(
            &json!({"type":"object","allOf":[{"$ref":"#/definitions/A"},{"$ref":"#/definitions/B"}],"definitions":{"A":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},"B":{"type":"object","properties":{"b":{"type":"string"}},"required":["b"]}}}),
        )
        .schema;
        assert_eq!(
            out,
            json!({"type":"object","properties":{"a":{"type":"string"},"b":{"type":"string"}},
                "required":["a","b"],"additionalProperties":false})
        );
        // A plain `$ref` keeps its `definitions` entry, closed; an unreferenced entry goes.
        let out = t(
            &json!({"type":"object","properties":{"a":{"$ref":"#/definitions/A"}},"definitions":{"A":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},"B":{"type":"object"}}}),
        )
        .schema;
        assert_eq!(out["properties"]["a"], json!({"$ref":"#/definitions/A"}));
        assert!(closed(&out["definitions"]["A"]));
        assert!(out["definitions"].get("B").is_none());
    }

    #[test]
    fn option_struct_root_keeps_target_closed() {
        // The root is not `type: "object"`, so the target is inlined into the branch.
        let out = t(
            &json!({"anyOf":[{"$ref":"#/$defs/S"},{"type":"null"}],"$defs":{"S":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        )
        .schema;
        assert!(out.get("$defs").is_none());
        assert_eq!(out["anyOf"][0]["additionalProperties"], json!(false));
    }

    #[test]
    fn plain_ref_from_closed_property_keeps_target_closed() {
        let out = t(
            &json!({"type":"object","properties":{"m":{"$ref":"#/$defs/M"}},"$defs":{"M":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        ).schema;
        assert_eq!(out["properties"]["m"], json!({"$ref":"#/$defs/M"}));
        assert_eq!(out["$defs"]["M"]["additionalProperties"], json!(false));
    }

    /// A root object with one property `p` that is a plain `$ref` to `r`, beside the entry
    /// `name` and an unreferenced entry `Other`.
    fn plain_ref_to(r: &str, name: &str) -> Value {
        json!({"type":"object","properties":{"p":{"$ref":r}},
            "$defs":{name:{"type":"object","properties":{"a":{"type":"string"}}},"Other":{"type":"object"}}})
    }

    #[test]
    fn ref_pointer_escapes_are_decoded() {
        for (r, name) in [
            ("#/$defs/a~1b", "a/b"),
            ("#/$defs/a~0b", "a~b"),
            ("#/$defs/a%20b", "a b"),
        ] {
            let out = t(&plain_ref_to(r, name)).schema;
            assert_eq!(out["properties"]["p"], json!({"$ref":r}), "{r}");
            assert!(closed(&out["$defs"][name]), "{r}");
            assert!(out["$defs"].get("Other").is_none(), "{r}");
        }
        // An invalid escape does not resolve.
        for r in ["#/$defs/a%2", "#/$defs/a%+1"] {
            let e = native_output_schema(&plain_ref_to(r, "a")).unwrap_err();
            assert_eq!(
                (e.keyword, e.pointer.as_str()),
                ("$ref", "/properties/p"),
                "{r}"
            );
        }
    }

    #[test]
    fn non_root_defs_with_forced_name_stay_closed() {
        // Step 2 removes the non-root `$defs` and merges the root entry `A` into the root.
        let out = t(
            &json!({"type":"object","properties":{"p":{"type":"object","properties":{"z":{"type":"string"}},"$defs":{"A":{"type":"object","properties":{"n":{"type":"string"}}}}}},"allOf":[{"$ref":"#/$defs/A"}],"$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        )
        .schema;
        assert_eq!(
            out,
            json!({"type":"object","properties":{
                "a":{"type":"string"},
                "p":{"type":"object","properties":{"z":{"type":"string"}},"additionalProperties":false}},
                "additionalProperties":false})
        );
    }

    fn closed(v: &Value) -> bool {
        v.get("additionalProperties") == Some(&json!(false))
    }

    #[test]
    fn plain_ref_property_keeps_target_closed() {
        let out = t(
            &json!({"type":"object","properties":{"a":{"$ref":"#/$defs/A"}},"$defs":{"A":{"type":"object","properties":{"x":{"type":"string"}}}}}),
        ).schema;
        assert!(closed(&out));
        assert!(closed(&out["$defs"]["A"]));
    }

    #[test]
    fn plain_array_of_struct_keeps_target_closed() {
        // The root is not `type: "object"`, so the target is inlined into `items`.
        let out = t(&json!({"type":"array","items":{"$ref":"#/$defs/A"},
            "$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}}}}}))
        .schema;
        assert!(out.get("$defs").is_none());
        assert!(closed(&out["items"]));
        let out = t(
            &json!({"type":"array","items":{"type":"object","properties":{"a":{"type":"string"}}}}),
        )
        .schema;
        assert!(closed(&out["items"]));
    }

    #[test]
    fn option_vec_of_struct_keeps_items_target_closed() {
        // The root is not `type: "object"`, so the target is inlined into `items`.
        let out = t(
            &json!({"anyOf":[{"type":"array","items":{"$ref":"#/$defs/A"}},{"type":"null"}],
            "$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        )
        .schema;
        assert!(out.get("$defs").is_none());
        assert!(closed(&out["anyOf"][0]["items"]));
        let out = t(
            &json!({"anyOf":[{"type":"array","items":{"type":"object","properties":{"a":{"type":"string"}}}},{"type":"null"}]}),
        )
        .schema;
        assert!(closed(&out["anyOf"][0]["items"]));
    }

    #[test]
    fn vec_of_option_and_vec_of_vec_stay_closed() {
        // The root is not `type: "object"`, so each target is inlined.
        let out = t(
            &json!({"type":"array","items":{"anyOf":[{"$ref":"#/$defs/A"},{"type":"null"}]},
            "$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}}}}}),
        )
        .schema;
        assert!(out.get("$defs").is_none());
        assert!(closed(&out["items"]["anyOf"][0]));
        let out = t(
            &json!({"type":"array","items":{"type":"array","items":{"$ref":"#/$defs/B"}},
            "$defs":{"B":{"type":"object","properties":{"b":{"type":"string"}}}}}),
        )
        .schema;
        assert!(out.get("$defs").is_none());
        assert!(closed(&out["items"]["items"]));
    }

    #[test]
    fn option_struct_root_without_required_keeps_target_closed() {
        // The root is not `type: "object"`, so the target is inlined into the branch.
        let out = t(&json!({"anyOf":[{"$ref":"#/$defs/A"},{"type":"null"}],
            "$defs":{"A":{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]}}}))
        .schema;
        assert!(closed(&out["anyOf"][0]));
        assert!(out.get("additionalProperties").is_none());
    }
}
