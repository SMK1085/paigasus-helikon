//! The closed-schema transform (R2.4). `transform` runs steps 0 to 9; the test helper `upto`
//! runs steps 0 to 1, 2, 5 or 8, and the test helper `t` runs `transform` and step 9 again.

use serde_json::Value;

use super::check::check_subset;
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
            let root = parse(schema, schema, "#", is_draft07(schema))?;
            Ok((to_value(&root), Report::default()))
        }
        2 => {
            check_input(schema)?;
            let draft07 = is_draft07(schema);
            let root = parse(schema, schema, "#", draft07)?;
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
    let root = parse(schema, schema, "#", draft07)?;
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

/// Test helper: [`transform`] that must succeed, with step 9 checked again on its output.
///
/// # Panics
///
/// Panics when the transform gives an error or the output is outside the API subset.
#[cfg(test)]
pub(super) fn t(s: &Value) -> NativeSchema {
    let out = transform(s).unwrap();
    check_subset(&out.schema).unwrap();
    out
}

#[cfg(test)]
thread_local! {
    /// Test hook: when `true`, [`transform`] breaks the output of step 8 before step 9, so a test
    /// can prove that `transform` runs step 9 on its own output.
    pub(super) static BREAK_OUTPUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test hook: with [`BREAK_OUTPUT`] set, open the root object (`additionalProperties: true`),
/// which is outside the API subset.
#[cfg(test)]
fn break_output(schema: Value) -> Value {
    let mut schema = schema;
    if BREAK_OUTPUT.with(std::cell::Cell::get) {
        if let Value::Object(m) = &mut schema {
            m.insert("additionalProperties".into(), Value::Bool(true));
        }
    }
    schema
}

/// Test hook: an input with this key makes [`transform`] panic with [`TestPanic`] of its string
/// value, so a test can prove that `native_output_schema` raises the panic again on the caller.
/// The hook reads the input, not a thread-local value, because the transform runs on its own
/// thread.
#[cfg(test)]
pub(super) const PANIC_KEY: &str = "x-helikon-test-panic";

/// Test hook: the panic payload of [`PANIC_KEY`].
#[cfg(test)]
#[derive(Debug, PartialEq)]
pub(super) struct TestPanic(pub(super) String);

/// Transform a raw JSON schema into a closed schema (steps 0 to 9).
///
/// # Errors
///
/// Returns [`UnsupportedSchema`] for a schema that native structured output cannot accept. The
/// error `internal` means that step 9 found the output outside the API subset (a bug).
pub(crate) fn transform(schema: &Value) -> Result<NativeSchema, UnsupportedSchema> {
    #[cfg(test)]
    if let Some(text) = schema.get(PANIC_KEY).and_then(Value::as_str) {
        std::panic::panic_any(TestPanic(text.to_owned()));
    }
    let (schema, report) = steps(schema, true)?;
    #[cfg(test)]
    let schema = break_output(schema);
    // Step 9: a safety net. A failure is a bug in steps 0 to 8, and no request is sent.
    check_subset(&schema)?;
    Ok(NativeSchema {
        schema,
        removed_branches: report.removed_branches,
        closed_free_objects: report.closed_free_objects,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::error::{ERROR_PREFIX, MAX_DEPTH};
    use super::super::input::tests::finished_chain;
    use super::*;
    use serde_json::json;

    #[test]
    fn transform_runs_steps_0_to_8() {
        let s = json!({"type":"object","properties":{"a":{"type":"string"}}});
        let out = t(&s);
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
    fn every_error_row_gives_keyword_pointer_and_prefix() {
        let o = |p: Value| json!({"type":"object","properties":{"p":p}});
        // A required `p`: step 8 removes an optional property that it makes `Never` (ruling C).
        let r = |p: Value| json!({"type":"object","properties":{"p":p},"required":["p"]});
        let rows: Vec<(Value, &str, &str)> = vec![
            (
                o(json!({"type":"object","additionalProperties":{"type":"integer"}})),
                "additionalProperties",
                "/properties/p",
            ),
            (
                o(json!({"patternProperties":{"^a":{}}})),
                "patternProperties",
                "/properties/p",
            ),
            (
                o(json!({"propertyNames":{}})),
                "propertyNames",
                "/properties/p",
            ),
            (
                o(json!({"unevaluatedProperties":true})),
                "unevaluatedProperties",
                "/properties/p",
            ),
            (o(json!({"const":{"a":1}})), "const", "/properties/p"),
            (o(json!({"enum":[[1]]})), "enum", "/properties/p"),
            (o(json!({"$ref":"#"})), "$ref", "/properties/p"),
            (o(json!({"prefixItems":[]})), "prefixItems", "/properties/p"),
            (o(json!({"items":[]})), "items", "/properties/p"),
            (
                o(json!({"additionalItems":{}})),
                "additionalItems",
                "/properties/p",
            ),
            (
                o(json!({"unevaluatedItems":{}})),
                "unevaluatedItems",
                "/properties/p",
            ),
            (o(json!({"contains":{}})), "contains", "/properties/p"),
            (o(json!({"minContains":1})), "minContains", "/properties/p"),
            (o(json!({"maxContains":1})), "maxContains", "/properties/p"),
            (
                o(json!({"dependentRequired":{}})),
                "dependentRequired",
                "/properties/p",
            ),
            (
                o(json!({"dependentSchemas":{}})),
                "dependentSchemas",
                "/properties/p",
            ),
            (
                o(json!({"dependencies":{}})),
                "dependencies",
                "/properties/p",
            ),
            (
                o(json!({"minProperties":1})),
                "minProperties",
                "/properties/p",
            ),
            (
                o(json!({"maxProperties":1})),
                "maxProperties",
                "/properties/p",
            ),
            (
                o(json!({"if":{},"then":{"required":["a"]}})),
                "then",
                "/properties/p",
            ),
            (
                o(json!({"if":{},"else":{"required":["a"]}})),
                "else",
                "/properties/p",
            ),
            (o(json!({"description":"any"})), "schema", "/properties/p"),
            (
                json!({"type":"object","properties":{"p":false},"required":["p"]}),
                "schema",
                "/properties/p",
            ),
            (
                r(json!({"properties":{"a":{"type":"string"}},"required":["b"]})),
                "required",
                "/properties/p",
            ),
            (
                r(
                    json!({"allOf":[{"type":"object","additionalProperties":false},{"properties":{"a":{"type":"string"}},"required":["a"]}]}),
                ),
                "allOf",
                "/properties/p",
            ),
            (
                o(json!({"type":"object","oneOf":[{"type":"string"}]})),
                "anyOf",
                "/properties/p",
            ),
        ];
        for (s, kw, ptr) in rows {
            let e = transform(&s).expect_err(&s.to_string());
            assert_eq!((e.keyword, e.pointer.as_str()), (kw, ptr), "{s}");
            assert!(e.to_string().starts_with(ERROR_PREFIX), "{e}");
        }
    }

    /// The error rows from the fix rounds that R2.5 does not list yet (Task 14 adds them).
    #[test]
    fn every_fix_round_error_row_gives_keyword_pointer_and_prefix() {
        let o = |p: Value| json!({"type":"object","properties":{"p":p}});
        let rows: Vec<(Value, &str, &str)> = vec![
            // A value that is not a schema at a subschema position.
            (o(json!(5)), "schema", "/properties/p"),
            (
                o(json!({"allOf":[{"type":"string"},"x"]})),
                "schema",
                "/properties/p/allOf/1",
            ),
            // An empty `allOf`, `anyOf` and `oneOf`.
            (o(json!({"allOf":[]})), "schema", "/properties/p"),
            (o(json!({"anyOf":[]})), "schema", "/properties/p"),
            (o(json!({"oneOf":[]})), "schema", "/properties/p"),
            // A malformed keyword value (step 0).
            (
                o(json!({"type":"string","allOf":5})),
                "schema",
                "/properties/p",
            ),
            (
                o(json!({"anyOf":{"type":"string"}})),
                "schema",
                "/properties/p",
            ),
            (o(json!({"properties":[]})), "schema", "/properties/p"),
            (
                o(json!({"type":"object","required":[1]})),
                "schema",
                "/properties/p",
            ),
            (o(json!({"type":"text"})), "schema", "/properties/p"),
            // `unevaluatedProperties: false` beside an input `anyOf` whose branches overlap.
            (
                o(
                    json!({"type":"object","properties":{"id":{"type":"string"}},"unevaluatedProperties":false,
                "anyOf":[{"properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]}),
                ),
                "unevaluatedProperties",
                "/properties/p",
            ),
            // All branches removed: by step 5 (a type conflict) and by step 8 (`required`).
            (
                o(json!({"type":"string","anyOf":[{"type":"integer"},{"type":"boolean"}]})),
                "anyOf",
                "/properties/p",
            ),
            (
                o(
                    json!({"anyOf":[{"type":"object","properties":{},"required":["a"]},
                {"type":"object","properties":{},"required":["b"]}]}),
                ),
                "anyOf",
                "/properties/p",
            ),
        ];
        for (s, kw, ptr) in rows {
            let e = transform(&s).expect_err(&s.to_string());
            assert_eq!((e.keyword, e.pointer.as_str()), (kw, ptr), "{s}");
            assert!(e.to_string().starts_with(ERROR_PREFIX), "{e}");
        }
    }

    /// One row for each error site of steps 0 to 8 that no other `transform` test reaches. The
    /// comment names the site.
    #[test]
    fn every_error_site_gives_keyword_pointer_and_prefix() {
        let o = |p: Value| json!({"type":"object","properties":{"p":p}});
        let rows: Vec<(Value, &str, &str)> = vec![
            // Step 0 (input.rs `check_keywords`): a non-root `$id` and the identity keywords.
            (
                o(json!({"type":"string","$id":"x"})),
                "$ref",
                "/properties/p",
            ),
            (
                o(json!({"type":"string","$anchor":"x"})),
                "$ref",
                "/properties/p",
            ),
            (
                o(json!({"type":"string","$dynamicRef":"#x"})),
                "$ref",
                "/properties/p",
            ),
            (
                o(json!({"type":"string","$recursiveRef":"#"})),
                "$ref",
                "/properties/p",
            ),
            // Step 0 (input.rs `follow`): a `$ref` that does not resolve, one that is not local,
            // and a recursive `$ref` through two entries (not `#`).
            (
                o(json!({"$ref":"#/$defs/Missing"})),
                "$ref",
                "/properties/p",
            ),
            (
                o(json!({"$ref":"https://example.com/s"})),
                "$ref",
                "/properties/p",
            ),
            (
                json!({"type":"object","properties":{"p":{"$ref":"#/$defs/A"}},"$defs":{
                "A":{"type":"object","properties":{"b":{"$ref":"#/$defs/B"}}},
                "B":{"type":"object","properties":{"a":{"$ref":"#/$defs/A"}}}}}),
                "$ref",
                "/$defs/B/properties/a",
            ),
            // merge.rs `both`: a `pattern` conflict on a node that is not a leaf (an object
            // type, and an `items` member).
            (
                o(json!({"allOf":[{"type":"string","pattern":"a"},
                {"type":["string","object"],"properties":{},"pattern":"b"}]})),
                "allOf",
                "/properties/p",
            ),
            (
                o(
                    json!({"allOf":[{"type":"string","pattern":"a"},{"pattern":"b","items":{"type":"string"}}]}),
                ),
                "allOf",
                "/properties/p",
            ),
            // The flag beside an overlapping input `anyOf` in the same member property schema,
            // and in the same `items` schema (distribute.rs, ruling I1). The member is normalized
            // before the merge, so the error comes before merge.rs `seal`. (A flag in one member
            // and an `anyOf` in another member is exact since the `seal` fix: see corpus.rs
            // `sealed_member_merges_with_an_any_of_member_exactly`.)
            (
                o(
                    json!({"allOf":[{"properties":{"f":{"type":"object","unevaluatedProperties":false,
                "anyOf":[{"properties":{"a":{"type":"string"}}},{"properties":{"b":{"type":"string"}}}]}}},
                {"properties":{"f":{"type":"object"}}}]}),
                ),
                "unevaluatedProperties",
                "/properties/p/allOf/0/properties/f",
            ),
            (
                o(
                    json!({"type":"array","items":{"unevaluatedProperties":false,
                "anyOf":[{"type":"object"},{"type":"object","properties":{"a":{"type":"string"}}}]},
                "allOf":[{"items":{"type":"object"}}]}),
                ),
                "unevaluatedProperties",
                "/properties/p/items",
            ),
            // distribute.rs `settle`: one source with an `Any` branch and only annotations, as a
            // property, at the root and as `items`.
            (
                o(json!({"description":"d","anyOf":[{},{"type":"string"}]})),
                "schema",
                "/properties/p",
            ),
            (json!({"anyOf":[true,{"type":"string"}]}), "schema", "#"),
            (
                o(json!({"type":"array","items":{"anyOf":[{},{"type":"string"}]}})),
                "schema",
                "/properties/p/items",
            ),
            // distribute.rs `distribute`: two sources and no value keyword; a combination of
            // `Any` branches is `Any`.
            (
                o(json!({"anyOf":[{}],"oneOf":[{}]})),
                "schema",
                "/properties/p",
            ),
            (
                json!({"anyOf":[{}],"oneOf":[{"type":"string"},{}]}),
                "schema",
                "#",
            ),
            // close.rs `visit`: a source that step 5 does not distribute, with an `Any` branch,
            // nested in a branch and in a kept entry.
            (
                o(json!({"anyOf":[{"anyOf":[{},{"type":"string"}]},{"type":"null"}]})),
                "schema",
                "/properties/p/anyOf/0",
            ),
            (
                json!({"type":"object","properties":{"p":{"$ref":"#/$defs/D"}},"$defs":{"D":{"anyOf":[{"type":"string"},{}]}}}),
                "schema",
                "/$defs/D",
            ),
            // close.rs `visit`: step 8 removes every branch (an undeclared required name, a
            // nested branch, and a required property that step 8 makes `Never`).
            (
                o(
                    json!({"type":"object","properties":{"id":{"type":"string"}},
                "anyOf":[{"properties":{"k":{"const":1}},"required":["k","m"]}]}),
                ),
                "anyOf",
                "/properties/p",
            ),
            (
                o(
                    json!({"anyOf":[{"anyOf":[{"type":"object","properties":{},"required":["a"]}]},
                {"type":"object","properties":{},"required":["b"]}]}),
                ),
                "anyOf",
                "/properties/p",
            ),
            (
                o(
                    json!({"anyOf":[{"type":"object","properties":{"z":{"type":"object","properties":{},"required":["q"]}},
                "required":["z"]}]}),
                ),
                "anyOf",
                "/properties/p",
            ),
        ];
        for (s, kw, ptr) in rows {
            let e = transform(&s).expect_err(&s.to_string());
            assert_eq!((e.keyword, e.pointer.as_str()), (kw, ptr), "{s}");
            assert!(e.to_string().starts_with(ERROR_PREFIX), "{e}");
        }
    }

    #[test]
    fn transform_runs_step_9_on_its_own_output() {
        // The test hook breaks the output of step 8. `transform` must then give `internal`.
        let s = json!({"type":"object","properties":{"a":{"type":"string"}}});
        BREAK_OUTPUT.with(|b| b.set(true));
        let r = transform(&s);
        BREAK_OUTPUT.with(|b| b.set(false));
        let e = r.unwrap_err();
        assert_eq!((e.keyword, e.pointer.as_str()), ("internal", "#"));
        assert_eq!(e.remedy, super::super::error::REMEDY_INTERNAL);
        // Without the hook, the same input passes.
        assert!(transform(&s).is_ok());
    }

    #[test]
    fn transform_output_passes_step_9() {
        let s = json!({"type":"object","properties":{"a":{"type":"string"},"m":{"$ref":"#/$defs/M"},
            "o":{"anyOf":[{"$ref":"#/$defs/M"},{"type":"null"}]}},"$defs":{"M":{"properties":{"x":{"type":"integer"}}}}});
        let out = t(&s);
        assert_eq!(
            out.schema["$defs"]["M"]["additionalProperties"],
            json!(false)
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

    #[test]
    fn alias_chain_at_the_depth_bound_passes_every_step() {
        // The longest chain that step 0 accepts must not overflow the stack of a test thread
        // (2 MiB) in the later steps either. A longer chain gives `size` in step 0.
        use super::super::input::tests::alias_chain;
        let out = t(&alias_chain(MAX_DEPTH - 3));
        assert_eq!(
            out.schema,
            json!({"type":"object","properties":{"r":{"$ref":"#/$defs/D0"}},
                "additionalProperties":false,"$defs":{"D0":{"type":"string"}}})
        );
        let e = transform(&alias_chain(20_000)).unwrap_err();
        assert_eq!(e.keyword, "size");
    }

    /// Run `f` on a thread with a 2 MiB stack, the default stack of a spawned thread and of a
    /// Tokio worker. A stack overflow aborts the test process, so it cannot pass as a result.
    pub(in crate::translate::native_schema) fn on_2_mib_stack<T: Send + 'static>(
        f: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap()
    }

    /// Put `inner` in place of the first string `"@"` in `template`. `json!` copies an
    /// interpolated value with a recursion, which a deep test input would overflow.
    fn put(template: Value, inner: Value) -> Value {
        fn find(v: &mut Value) -> Option<&mut Value> {
            if v == "@" {
                return Some(v);
            }
            match v {
                Value::Object(m) => m.values_mut().find_map(find),
                Value::Array(a) => a.iter_mut().find_map(find),
                _ => None,
            }
        }
        let mut t = template;
        *find(&mut t).expect("the template has a marker") = inner;
        t
    }

    /// `n` levels of `template` around `leaf`, each level at the marker `"@"`.
    fn nest(n: usize, template: &Value, leaf: Value) -> Value {
        (0..n).fold(leaf, |v, _| put(template.clone(), v))
    }

    /// A root object with the property `r` (a `$ref` to `D0`) and `$defs` entries `D0` to `Dn`.
    /// Each `Dk` with `k < n` is `link` of the `$ref` string of `Dk+1`, and `Dn` is a string. With
    /// `root_any_of`, the root is an `anyOf` of the `$ref` and `null`, so step 2 inlines every
    /// `$ref`.
    fn chain(n: usize, link: fn(String) -> Value, root_any_of: bool) -> Value {
        let mut defs = serde_json::Map::new();
        for i in 0..n {
            defs.insert(format!("D{i}"), link(format!("#/$defs/D{}", i + 1)));
        }
        defs.insert(format!("D{n}"), json!({"type":"string"}));
        let mut root = if root_any_of {
            json!({"anyOf":[{"$ref":"#/$defs/D0"},{"type":"null"}]})
        } else {
            json!({"type":"object","properties":{"r":{"$ref":"#/$defs/D0"}}})
        };
        root["$defs"] = Value::Object(defs);
        root
    }

    /// The deep inputs of the stack tests, one for each recursion of steps 1 to 8: `(name, input
    /// with n levels)`. `chain` links are `$ref` targets; the other inputs nest inline.
    #[allow(clippy::type_complexity)]
    fn deep_inputs() -> Vec<(&'static str, Box<dyn Fn(usize) -> Value>)> {
        let string = || json!({"type":"string"});
        let object = json!({"type":"object","properties":{"a":"@"}});
        let in_property = |v: Value| put(json!({"type":"object","properties":{"p":"@"}}), v);
        vec![
            // `parse`, `walk`, `children` and `visit` on nested objects.
            ("properties", Box::new(move |n| nest(n, &object, string()))),
            (
                "items",
                Box::new(move |n| {
                    in_property(nest(n, &json!({"type":"array","items":"@"}), string()))
                }),
            ),
            // `settle` and `fold` on nested `allOf` members.
            (
                "allOf",
                Box::new(move |n| in_property(nest(n, &json!({"allOf":["@"]}), string()))),
            ),
            (
                "anyOf",
                Box::new(move |n| {
                    in_property(nest(n, &json!({"anyOf":["@",{"type":"null"}]}), string()))
                }),
            ),
            // `combine` and `both`: the merge of two deep objects.
            (
                "merge",
                Box::new(|n| {
                    let object = json!({"type":"object","properties":{"a":"@"}});
                    let deep = || nest(n, &object, json!({"type":"string"}));
                    put(
                        put(json!({"type":"object","allOf":["@","@"]}), deep()),
                        deep(),
                    )
                }),
            ),
            // `distribute`: a flattened node in each branch.
            (
                "distribute",
                Box::new(|n| {
                    let t = json!({"type":"object",
                    "anyOf":[{"properties":{"x":"@"}},{"properties":{"y":{"type":"string"}}}]});
                    nest(n, &t, json!({"type":"string"}))
                }),
            ),
            // `Defs::form` in `Defs::form`: a `$ref` beside a keyword is a merge.
            (
                "ref composition",
                Box::new(|n| chain(n, |r| json!({"$ref":r,"description":"d"}), false)),
            ),
            (
                "allOf $ref",
                Box::new(|n| chain(n, |r| json!({"allOf":[{"$ref":r}]}), false)),
            ),
            (
                "property ref composition",
                Box::new(|n| {
                    let link = |r| json!({"type":"object","properties":{"a":{"$ref":r,"description":"d"}}});
                    chain(n, link, false)
                }),
            ),
            // `Finisher::node` and `visit`: a root that is not an object inlines each `$ref`.
            (
                "inlined objects",
                Box::new(|n| {
                    chain(
                        n,
                        |r| json!({"type":"object","properties":{"a":{"$ref":r}}}),
                        true,
                    )
                }),
            ),
            // The alias chains of `Finisher::node` (a loop) and of step 0.
            (
                "alias",
                Box::new(|n| chain(n, |r| json!({"$ref":r}), false)),
            ),
            ("finished aliases", Box::new(finished_chain)),
        ]
    }

    #[test]
    fn deep_inputs_give_size_and_no_stack_overflow() {
        // Each input is deeper than one that overflowed a 2 MiB stack in a debug build before
        // the stack budget. Each gives `size` at a pointer now.
        for (name, n) in [
            ("properties", 200),
            ("items", 200),
            ("allOf", 200),
            ("anyOf", 200),
            ("merge", 100),
            ("distribute", 100),
            ("ref composition", 100),
            ("allOf $ref", 100),
            ("property ref composition", 60),
            ("finished aliases", 20_000),
        ] {
            let e = on_2_mib_stack(move || run(name, n).unwrap_err());
            assert_eq!(e.keyword, "size", "{name}");
            assert_ne!(e.pointer, "#", "{name}");
        }
    }

    #[test]
    fn deep_values_give_size_and_no_stack_overflow() {
        // Step 1 copies each node map with its values, also an unreferenced `$defs` entry.
        let deep = || (0..5_000).fold(json!(1), |v, _| Value::Array(vec![v]));
        let (default, defs) = on_2_mib_stack(move || {
            let mut a = json!({"type":"object","properties":{"a":{"type":"string"}}});
            a["properties"]["a"]["default"] = deep();
            let mut b = json!({"type":"object","properties":{"a":{"type":"string"}}});
            b["$defs"] = json!({"X":"@"});
            b["$defs"]["X"] = deep();
            let r = (transform(&a).unwrap_err(), transform(&b).unwrap_err());
            // `serde_json` drops a value with a recursion, so these values are not dropped.
            std::mem::forget((a, b));
            r
        });
        assert_eq!(default.keyword, "size");
        assert!(default.pointer.starts_with("/properties/a/default/0/0"));
        assert_eq!(defs.keyword, "size");
        assert!(defs.pointer.starts_with("/$defs/X/0/0"));
    }

    /// [`transform`] of the deep input `name` with `n` levels. `serde_json` drops a value with a
    /// recursion, so the input is not dropped: only the transform is under test.
    fn run(name: &str, n: usize) -> Result<NativeSchema, UnsupportedSchema> {
        let (_, input) = deep_inputs().into_iter().find(|(k, _)| *k == name).unwrap();
        let input = input(n);
        let r = transform(&input);
        std::mem::forget(input);
        r
    }

    /// The largest `n` for which the deep input `name` passes the transform, and the error for
    /// `n + 1`. The search runs on a 2 MiB stack.
    fn bound(name: &'static str) -> (usize, UnsupportedSchema) {
        on_2_mib_stack(move || {
            let (mut ok, mut fails) = (1, 2 * MAX_DEPTH);
            assert!(run(name, ok).is_ok(), "{name}");
            let mut error = run(name, fails).unwrap_err();
            while fails - ok > 1 {
                let mid = (ok + fails) / 2;
                match run(name, mid) {
                    Ok(_) => ok = mid,
                    Err(e) => (fails, error) = (mid, e),
                }
            }
            (ok, error)
        })
    }

    #[test]
    fn each_recursion_passes_at_its_bound_and_gives_size_past_it() {
        // The bounds follow from the constants (`MAX_DEPTH`, `MAX_JSON_DEPTH`, `STACK_BUDGET`
        // and the frame sizes), so they are the same on each platform. The input at the bound
        // passes every step on a 2 MiB stack; one more level gives `size`.
        for (name, at_bound) in [
            // `MAX_JSON_DEPTH`: two JSON levels for each object level.
            ("properties", 63),
            ("items", 67),
            ("allOf", 62),
            ("anyOf", 62),
            ("merge", 41),
            ("distribute", 31),
            ("ref composition", 34),
            ("allOf $ref", 34),
            ("property ref composition", 22),
            ("inlined objects", 108),
            // `MAX_DEPTH`: the root, `r` and `D0` to `D253`.
            ("alias", MAX_DEPTH - 3),
            // `MAX_DEPTH`: the root, `p…`, `D…` to `D0` and its property `z`.
            ("finished aliases", MAX_DEPTH - 4),
        ] {
            let (n, e) = bound(name);
            assert_eq!(n, at_bound, "{name}");
            assert_eq!(e.keyword, "size", "{name}");
        }
    }

    /// Run `f` on a scoped thread with a stack of `bytes`. A stack overflow aborts the test
    /// process, so it cannot pass as a result.
    fn on_stack<T: Send>(bytes: usize, f: impl FnOnce() -> T + Send) -> T {
        std::thread::scope(|s| {
            std::thread::Builder::new()
                .stack_size(bytes)
                .spawn_scoped(s, f)
                .unwrap()
                .join()
                .unwrap()
        })
    }

    #[test]
    fn native_output_schema_does_not_use_the_stack_of_the_caller() {
        // `native_output_schema` runs the transform on its own thread, so a caller with a small
        // stack (the Windows main thread has 1 MiB) gets the same result as a 2 MiB thread. The
        // inputs are the deepest inputs of the stack tests: each recursion at its bound, and one
        // input that gives `size` for each recursion.
        use super::super::native_output_schema;
        for (name, n) in [
            ("properties", 63),
            ("items", 67),
            ("allOf", 62),
            ("anyOf", 62),
            ("merge", 41),
            ("distribute", 31),
            ("ref composition", 34),
            ("allOf $ref", 34),
            ("property ref composition", 22),
            ("inlined objects", 108),
            ("alias", MAX_DEPTH - 3),
            ("finished aliases", MAX_DEPTH - 4),
            ("properties", 200),
            ("items", 200),
            ("allOf", 200),
            ("anyOf", 200),
            ("merge", 100),
            ("distribute", 100),
            ("ref composition", 100),
            ("allOf $ref", 100),
            ("property ref composition", 60),
            ("finished aliases", 20_000),
        ] {
            let (_, input) = deep_inputs().into_iter().find(|(k, _)| *k == name).unwrap();
            let input = input(n);
            let expected = on_stack(2 << 20, || transform(&input));
            let small = on_stack(256 << 10, || native_output_schema(&input));
            assert_eq!(small, expected, "{name} {n}");
            // `serde_json` drops a value with a recursion, so the input is not dropped.
            std::mem::forget(input);
        }
    }

    /// Steps 0 to 8 on `schema`, with `edit` applied to the root after step 1. `serde_json`
    /// sorts the keys of a map here, so `edit` puts the properties in the order of an input that
    /// `serde_json/preserve_order` keeps. Return the closed root.
    fn closed_root(schema: &Value, edit: impl FnOnce(&mut Node)) -> Node {
        check_input(schema).unwrap();
        let draft07 = is_draft07(schema);
        let mut root = parse(schema, schema, "#", draft07).unwrap();
        edit(&mut root);
        let mut defs = Defs::new(schema, draft07);
        let mut budget = Budget::new();
        let root = normalize(root, &mut defs, &mut budget, &mut Report::default()).unwrap();
        let (root, _) = finish(root, &mut defs, &mut budget).unwrap();
        close(root, Position::Root, &mut Report::default()).unwrap()
    }

    /// The property names of `n` in the order that `to_value` writes them.
    fn names(n: &Node) -> Vec<&str> {
        n.properties
            .iter()
            .flat_map(|p| p.keys())
            .map(String::as_str)
            .collect()
    }

    /// Put the properties of `n` in the order `order`.
    fn reorder(n: &mut Node, order: &[&str]) {
        let mut p: Vec<(String, Node)> = n.properties.take().unwrap().into_iter().collect();
        p.sort_by_key(|(k, _)| order.iter().position(|o| o == k));
        n.properties = Some(p.into_iter().collect());
    }

    #[test]
    fn a_plain_object_keeps_the_input_order_of_its_properties() {
        let s = json!({"type":"object","properties":{"a":{"type":"string"},"m":{"type":"string"},
            "z":{"type":"object","properties":{"b":{"type":"string"},"y":{"type":"string"}}}}});
        let root = closed_root(&s, |root| {
            reorder(root, &["z", "a", "m"]);
            let z = root.properties.as_mut().unwrap().get_mut("z").unwrap();
            reorder(z, &["y", "b"]);
        });
        assert_eq!(names(&root), ["z", "a", "m"]);
        assert_eq!(names(&root.properties.as_ref().unwrap()["z"]), ["y", "b"]);
    }

    #[test]
    fn an_all_of_merge_keeps_the_first_order_then_the_new_names() {
        let s = json!({"type":"object","allOf":[
            {"properties":{"m":{"type":"string"},"z":{"type":"string"}}},
            {"properties":{"a":{"type":"string"},"c":{"type":"string"},"z":{"type":"string"}}}]});
        assert_eq!(names(&closed_root(&s, |_| {})), ["m", "z", "a", "c"]);
        // The own properties of the node come first.
        let s = json!({"type":"object","properties":{"z":{"type":"string"}},
            "allOf":[{"properties":{"a":{"type":"string"}}}]});
        assert_eq!(names(&closed_root(&s, |_| {})), ["z", "a"]);
    }

    #[test]
    fn a_ref_target_keeps_its_order_in_a_merge() {
        let s = json!({"type":"object","allOf":[{"$ref":"#/$defs/T"},
            {"properties":{"a":{"type":"string"}}}],
            "$defs":{"T":{"type":"object","properties":{"m":{"type":"string"},"n":{"type":"string"}}}}});
        assert_eq!(names(&closed_root(&s, |_| {})), ["m", "n", "a"]);
        // A `$ref` beside `properties`: the own properties, then those of the target.
        let s = json!({"type":"object","properties":{"r":{"$ref":"#/$defs/T",
            "properties":{"z":{"type":"string"}}}},
            "$defs":{"T":{"type":"object","properties":{"m":{"type":"string"},"n":{"type":"string"}}}}});
        let root = closed_root(&s, |_| {});
        assert_eq!(
            names(&root.properties.as_ref().unwrap()["r"]),
            ["z", "m", "n"]
        );
    }

    #[test]
    fn a_distributed_branch_keeps_the_own_order_then_the_branch_names() {
        let s = json!({"type":"object","properties":{"z":{"type":"string"}},
            "anyOf":[{"properties":{"b":{"type":"string"}}},{"properties":{"a":{"type":"string"}}}]});
        let root = closed_root(&s, |_| {});
        let branches = &root.any_of[0].branches;
        assert_eq!(names(&branches[0]), ["z", "b"]);
        assert_eq!(names(&branches[1]), ["z", "a"]);
    }

    #[test]
    fn plain_properties_of_all_members_come_before_distributed_branch_properties() {
        // Step 3 merges the plain properties of the members first. Step 5 then merges each
        // branch of the `anyOf`, so its properties follow, also from an earlier member.
        let s = json!({"type":"object","allOf":[{"anyOf":[{"properties":{"b":{"type":"string"}}}]},
            {"properties":{"a":{"type":"string"}}}]});
        let root = closed_root(&s, |_| {});
        // The root is an `anyOf` with the one distributed branch.
        assert_eq!(names(&root.any_of[0].branches[0]), ["a", "b"]);
        // The review finding used `{}` properties. Step 8 rejects a `{}` property (`schema`), so
        // the test uses typed properties. The order is decided before step 8.
    }

    #[test]
    fn native_output_schema_raises_a_transform_panic_again_on_the_caller() {
        use super::super::native_output_schema;
        let s = json!({PANIC_KEY: "boom"});
        let caller = std::thread::current().id();
        let payload = std::panic::catch_unwind(|| native_output_schema(&s)).unwrap_err();
        assert_eq!(std::thread::current().id(), caller);
        assert_eq!(
            payload.downcast_ref::<TestPanic>(),
            Some(&TestPanic("boom".into()))
        );
    }

    #[test]
    fn nodes_that_differ_only_in_property_order_are_equal() {
        let s = json!({"type":"object","properties":{"a":{"type":"string"},"m":{"type":"integer"},
            "z":{"type":"boolean"}}});
        let sorted = closed_root(&s, |_| {});
        let other = closed_root(&s, |root| reorder(root, &["z", "a", "m"]));
        assert_eq!(names(&other), ["z", "a", "m"]);
        assert_eq!(sorted, other);
        assert_eq!(to_value(&sorted), to_value(&other));
    }

    #[test]
    fn the_stack_budget_is_free_after_each_transform() {
        use super::super::error::Frame;
        on_2_mib_stack(|| {
            assert_eq!(run("merge", 200).unwrap_err().keyword, "size");
            assert_eq!(Frame::in_use(), 0);
            assert!(run("merge", 3).is_ok());
            assert_eq!(Frame::in_use(), 0);
        });
    }
}
