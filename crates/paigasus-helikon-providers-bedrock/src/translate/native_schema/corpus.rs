//! Test corpus: the schemars types of R2.8, their error cases, and the determinism test.
//!
//! Each case derives its schema with `schemars` 1.x and lists Rust values (every variant, `Some`
//! and `None`). The test transforms the schema, checks step 9 and the equivalence harness, checks
//! that S' accepts each Rust value, and checks that each sample that S and S' both accept
//! deserializes into the Rust type.

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroI32;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// One schemars type of the corpus.
pub(crate) struct CorpusCase {
    /// The case name.
    pub(crate) name: &'static str,
    /// The schemars schema S.
    pub(crate) schema: Value,
    /// The serialized Rust values.
    pub(crate) values: Vec<Value>,
    /// `true` when the value deserializes into the Rust type.
    pub(crate) deserializes: fn(&Value) -> bool,
    /// `true` when `deserializes` reads the Rust type that gave the schema. A twin case (serde
    /// cannot read the output of its type) and a hand-written schema check only the wire shape.
    pub(crate) own_type: bool,
}

fn de<T: DeserializeOwned>(v: &Value) -> bool {
    serde_json::from_value::<T>(v.clone()).is_ok()
}

/// The case of the type `T` with the Rust values `values`.
pub(crate) fn case<T: JsonSchema + Serialize + DeserializeOwned>(
    name: &'static str,
    values: Vec<T>,
) -> CorpusCase {
    CorpusCase {
        name,
        schema: serde_json::to_value(schemars::schema_for!(T)).unwrap(),
        values: values
            .iter()
            .map(|v| serde_json::to_value(v).unwrap_or_else(|e| panic!("{name}: {e}")))
            .collect(),
        deserializes: de::<T>,
        own_type: true,
    }
}

// 1. Internally tagged enum: unit, newtype-struct and struct variants.

#[derive(Serialize, Deserialize, JsonSchema, Clone)]
struct Money {
    amount: f64,
    currency: String,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone)]
#[serde(tag = "type")]
enum Internal {
    Unit,
    Newtype(Money),
    Struct { a: String, b: Option<u32> },
}

fn internal_values() -> Vec<Internal> {
    vec![
        Internal::Unit,
        Internal::Newtype(Money {
            amount: 1.5,
            currency: "EUR".into(),
        }),
        Internal::Struct {
            a: "a".into(),
            b: Some(1),
        },
        Internal::Struct {
            a: "a".into(),
            b: None,
        },
    ]
}

/// The live-test `LedgerEntry`: a newtype struct variant and a struct variant.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
enum LedgerEntry {
    Deposit(Money),
    Transfer {
        from: String,
        to: String,
        amount: f64,
    },
}

// 2. Adjacently tagged enum.

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(tag = "t", content = "c")]
enum Adjacent {
    Unit,
    Newtype(u32),
    Struct { a: String },
}

// 3. Externally tagged enum, also flattened.

#[derive(Serialize, Deserialize, JsonSchema)]
enum External {
    A,
    B,
    S { x: String },
}

#[derive(Serialize, Deserialize, JsonSchema)]
enum ExternalData {
    N(u32),
    S { x: String },
}

/// serde cannot serialize a flattened unit variant, so only `S` is a value. The string branch of
/// `External` meets the object parent and is removed.
#[derive(Serialize, Deserialize, JsonSchema)]
struct FlattenExternalUnits {
    id: String,
    #[serde(flatten)]
    e: External,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct FlattenExternal {
    id: String,
    #[serde(flatten)]
    e: ExternalData,
}

// 4. Untagged enum, also flattened, and with a `deny_unknown_fields` variant struct.

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
enum Untagged {
    A { x: String },
    B { y: u32, z: Option<bool> },
    C(u32),
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
enum UntaggedObj {
    A { x: String },
    B { y: u32 },
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct FlattenUntagged {
    id: String,
    #[serde(flatten)]
    u: UntaggedObj,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Strict {
    s: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Loose {
    l: u32,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
enum UntaggedDeny {
    Strict(Strict),
    Loose(Loose),
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct FlattenUntaggedDeny {
    id: String,
    #[serde(flatten)]
    u: UntaggedDeny,
}

// 5. Flatten of a struct and of an internally tagged enum.

#[derive(Serialize, Deserialize, JsonSchema)]
struct Inner {
    a: String,
    b: Option<u32>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct FlattenStruct {
    id: String,
    #[serde(flatten)]
    inner: Inner,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone)]
#[serde(tag = "kind")]
enum Kind {
    A { x: String },
    B { y: i64 },
    U,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct FlattenInternal {
    id: String,
    #[serde(flatten)]
    k: Kind,
}

// 6. Two flattened enums (the product).

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode")]
enum Mode {
    M { m: String },
    N { n: bool },
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct TwoFlattened {
    id: String,
    #[serde(flatten)]
    k: Kind,
    #[serde(flatten)]
    m: Mode,
}

// 7. `Option` of a flattened internally tagged and of a flattened untagged enum.

#[derive(Serialize, Deserialize, JsonSchema)]
struct OptionFlattenInternal {
    id: String,
    #[serde(flatten)]
    k: Option<Kind>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct OptionFlattenUntagged {
    id: String,
    #[serde(flatten)]
    u: Option<UntaggedObj>,
}

// 8. and 9. `deny_unknown_fields` with a flattened enum (`unevaluatedProperties`).

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DenyFlatten {
    id: String,
    #[serde(flatten)]
    k: Kind,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DenyOptionFlatten {
    id: String,
    #[serde(flatten)]
    x: Option<Kind>,
}

/// Parked N1: two flattened `Option<TaggedEnum>` fields under `deny_unknown_fields`.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DenyTwoOptions {
    id: String,
    #[serde(flatten)]
    k: Option<Kind>,
    #[serde(flatten)]
    m: Option<Mode>,
}

// serde does not support `deny_unknown_fields` together with `flatten`: it rejects its own output
// of the three types above (test `serde_rejects_its_own_deny_flatten_output`). The Rust check of
// these cases thus uses a twin type without `deny_unknown_fields`. The schema stays the schemars
// schema of the `deny_unknown_fields` type.

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(Deserialize)]
struct OpenFlatten {
    id: String,
    #[serde(flatten)]
    k: Kind,
}

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(Deserialize)]
struct OpenOptionFlatten {
    id: String,
    #[serde(flatten)]
    x: Option<Kind>,
}

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(Deserialize)]
struct OpenTwoOptions {
    id: String,
    #[serde(flatten)]
    k: Option<Kind>,
    #[serde(flatten)]
    m: Option<Mode>,
}

/// `c` with the Rust check `deserializes`.
fn twin(c: CorpusCase, deserializes: fn(&Value) -> bool) -> CorpusCase {
    CorpusCase {
        deserializes,
        own_type: false,
        ..c
    }
}

// 10. Options, vectors and `Result`.

#[derive(Serialize, Deserialize, JsonSchema)]
struct Containers {
    a: Option<u32>,
    b: Option<Inner>,
    c: Option<External>,
    v: Vec<u32>,
    w: Vec<Option<u32>>,
    r: Result<u32, String>,
}

// 10b. One enum type used in two fields: a kept `$defs` entry with `anyOf` and two use sites.

#[derive(Serialize, Deserialize, JsonSchema)]
struct TwoUses {
    a: Internal,
    b: Vec<Internal>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
enum UntaggedUnit {
    A { x: String },
    Unit,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct UntaggedUnitTwice {
    a: UntaggedUnit,
    b: Option<UntaggedUnit>,
}

// 11. to 13.

#[derive(Serialize, Deserialize, JsonSchema)]
struct NonZero {
    n: NonZeroI32,
}

#[derive(Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord)]
enum UnitKey {
    A,
    B,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct UnitKeyMap {
    m: BTreeMap<UnitKey, u32>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Array3 {
    a: [u32; 3],
}

/// Every schemars type of the corpus (R2.8, "schemars types").
pub(crate) fn corpus() -> Vec<CorpusCase> {
    let kinds = || vec![Kind::A { x: "x".into() }, Kind::B { y: -2 }, Kind::U];
    let modes = || vec![Mode::M { m: "m".into() }, Mode::N { n: false }];
    let mut out = vec![
        case("internally_tagged", internal_values()),
        case(
            "ledger_entry",
            vec![
                LedgerEntry::Deposit(Money {
                    amount: 100.0,
                    currency: "USD".into(),
                }),
                LedgerEntry::Transfer {
                    from: "a".into(),
                    to: "b".into(),
                    amount: 2.5,
                },
            ],
        ),
        case(
            "adjacently_tagged",
            vec![
                Adjacent::Unit,
                Adjacent::Newtype(3),
                Adjacent::Struct { a: "a".into() },
            ],
        ),
        case(
            "externally_tagged",
            vec![External::A, External::B, External::S { x: "x".into() }],
        ),
        case(
            "flattened_externally_tagged",
            vec![
                FlattenExternal {
                    id: "i".into(),
                    e: ExternalData::N(4),
                },
                FlattenExternal {
                    id: "i".into(),
                    e: ExternalData::S { x: "x".into() },
                },
            ],
        ),
        case(
            "flattened_externally_tagged_with_units",
            vec![FlattenExternalUnits {
                id: "i".into(),
                e: External::S { x: "x".into() },
            }],
        ),
        case(
            "untagged",
            vec![
                Untagged::A { x: "x".into() },
                Untagged::B {
                    y: 1,
                    z: Some(true),
                },
                Untagged::B { y: 1, z: None },
                Untagged::C(5),
            ],
        ),
        case(
            "flattened_untagged",
            vec![
                FlattenUntagged {
                    id: "i".into(),
                    u: UntaggedObj::A { x: "x".into() },
                },
                FlattenUntagged {
                    id: "i".into(),
                    u: UntaggedObj::B { y: 2 },
                },
            ],
        ),
        // The `Strict` variant is removed (its closed struct forbids `id`), so S rejects its
        // values, although serde reads them: only the `Loose` value is listed (R2.4 step 5).
        case(
            "flattened_untagged_deny",
            vec![FlattenUntaggedDeny {
                id: "i".into(),
                u: UntaggedDeny::Loose(Loose { l: 1 }),
            }],
        ),
        case(
            "flattened_struct",
            vec![
                FlattenStruct {
                    id: "i".into(),
                    inner: Inner {
                        a: "a".into(),
                        b: Some(1),
                    },
                },
                FlattenStruct {
                    id: "i".into(),
                    inner: Inner {
                        a: "a".into(),
                        b: None,
                    },
                },
            ],
        ),
        case(
            "flattened_internally_tagged",
            kinds()
                .into_iter()
                .map(|k| FlattenInternal { id: "i".into(), k })
                .collect(),
        ),
        case(
            "two_flattened_enums",
            kinds()
                .into_iter()
                .flat_map(|k| {
                    modes().into_iter().map(move |m| TwoFlattened {
                        id: "i".into(),
                        k: k.clone(),
                        m,
                    })
                })
                .collect(),
        ),
        case(
            "option_flattened_internally_tagged",
            kinds()
                .into_iter()
                .map(Some)
                .chain([None])
                .map(|k| OptionFlattenInternal { id: "i".into(), k })
                .collect(),
        ),
        case(
            "option_flattened_untagged",
            vec![
                OptionFlattenUntagged {
                    id: "i".into(),
                    u: Some(UntaggedObj::A { x: "x".into() }),
                },
                OptionFlattenUntagged {
                    id: "i".into(),
                    u: Some(UntaggedObj::B { y: 2 }),
                },
                OptionFlattenUntagged {
                    id: "i".into(),
                    u: None,
                },
            ],
        ),
        twin(
            case(
                "deny_unknown_fields_flattened_enum",
                kinds()
                    .into_iter()
                    .map(|k| DenyFlatten { id: "i".into(), k })
                    .collect(),
            ),
            de::<OpenFlatten>,
        ),
        twin(
            case(
                "deny_option_flatten",
                kinds()
                    .into_iter()
                    .map(Some)
                    .chain([None])
                    .map(|x| DenyOptionFlatten { id: "i".into(), x })
                    .collect(),
            ),
            de::<OpenOptionFlatten>,
        ),
        twin(
            case("deny_two_flattened_options", {
                let mut v = Vec::new();
                for k in kinds().into_iter().map(Some).chain([None]) {
                    for m in modes().into_iter().map(Some).chain([None]) {
                        v.push(DenyTwoOptions {
                            id: "i".into(),
                            k: k.clone(),
                            m,
                        });
                    }
                }
                v
            }),
            de::<OpenTwoOptions>,
        ),
        case(
            "containers",
            vec![
                Containers {
                    a: Some(1),
                    b: Some(Inner {
                        a: "a".into(),
                        b: Some(2),
                    }),
                    c: Some(External::S { x: "x".into() }),
                    v: vec![1, 2],
                    w: vec![Some(1), None],
                    r: Ok(1),
                },
                Containers {
                    a: None,
                    b: None,
                    c: None,
                    v: vec![],
                    w: vec![],
                    r: Err("e".into()),
                },
                Containers {
                    a: None,
                    b: None,
                    c: Some(External::A),
                    v: vec![],
                    w: vec![None],
                    r: Ok(0),
                },
            ],
        ),
        case(
            "internal_enum_used_twice",
            internal_values()
                .into_iter()
                .map(|a| TwoUses {
                    a,
                    b: internal_values(),
                })
                .collect(),
        ),
        case(
            "untagged_unit_used_twice",
            vec![
                UntaggedUnitTwice {
                    a: UntaggedUnit::A { x: "x".into() },
                    b: Some(UntaggedUnit::Unit),
                },
                UntaggedUnitTwice {
                    a: UntaggedUnit::Unit,
                    b: Some(UntaggedUnit::A { x: "y".into() }),
                },
                UntaggedUnitTwice {
                    a: UntaggedUnit::Unit,
                    b: None,
                },
            ],
        ),
        case(
            "non_zero_i32",
            vec![NonZero {
                n: NonZeroI32::new(-3).unwrap(),
            }],
        ),
        case(
            "unit_enum_key_map",
            vec![
                UnitKeyMap {
                    m: BTreeMap::from([(UnitKey::A, 1), (UnitKey::B, 2)]),
                },
                UnitKeyMap { m: BTreeMap::new() },
            ],
        ),
        case("array_of_3", vec![Array3 { a: [1, 2, 3] }]),
    ];
    // 14. The `rust_decimal::Decimal` shape, written by hand (the crate is not in Cargo.lock).
    out.push(CorpusCase {
        name: "decimal_shape",
        schema: json!({"$schema":"https://json-schema.org/draft/2020-12/schema","title":"Price",
            "type":"object","properties":{"d":{"type":["string","number"],
            "pattern":"^-?[0-9]+(\\.[0-9]+)?$"}},"required":["d"]}),
        values: vec![json!({"d":"1.5"}), json!({"d":2})],
        deserializes: |v| v["d"].is_string() || v["d"].is_number(),
        own_type: false,
    });
    out
}

// The error cases.

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(JsonSchema)]
struct StringMap {
    m: HashMap<String, u32>,
}

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(JsonSchema)]
struct IntegerMap {
    m: HashMap<u32, u32>,
}

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(JsonSchema)]
struct Node {
    children: Vec<Node>,
}

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(JsonSchema)]
struct Tuple {
    t: (u32, String),
}

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(JsonSchema)]
struct PlainValue {
    v: Value,
}

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(JsonSchema)]
struct DocumentedValue {
    /// Free-form data.
    v: Value,
}

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(JsonSchema, Deserialize)]
struct DefaultValue {
    #[serde(default)]
    v: Value,
}

#[allow(dead_code)] // Only the schema or the `Deserialize` check reads this type.
#[derive(JsonSchema)]
struct ValueVec {
    v: Vec<Value>,
}

fn schema<T: JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap()
}

/// The error cases of R2.8: (name, schema, the keyword of the early error).
pub(crate) fn error_corpus() -> Vec<(&'static str, Value, &'static str)> {
    vec![
        (
            "hash_map_string_key",
            schema::<StringMap>(),
            "additionalProperties",
        ),
        (
            "hash_map_integer_key",
            schema::<IntegerMap>(),
            "patternProperties",
        ),
        ("recursive_node", schema::<Node>(), "$ref"),
        ("tuple", schema::<Tuple>(), "prefixItems"),
        ("value_plain", schema::<PlainValue>(), "schema"),
        ("value_documented", schema::<DocumentedValue>(), "schema"),
        ("value_default", schema::<DefaultValue>(), "schema"),
        ("value_vec", schema::<ValueVec>(), "schema"),
    ]
}

#[cfg(test)]
mod tests {
    use super::super::check::check_subset;
    use super::super::equiv::{assert_equivalent, relax, samples, SEED};
    use super::super::pipeline::transform;
    use super::*;

    #[test]
    fn corpus_types_transform_and_round_trip() {
        for c in corpus() {
            let out =
                transform(&c.schema).unwrap_or_else(|e| panic!("{}: {e}\n{}", c.name, c.schema));
            check_subset(&out.schema).unwrap_or_else(|e| panic!("{}: {e}", c.name));
            assert_equivalent(&c.schema, &out.schema);
            let sp = jsonschema::validator_for(&out.schema).unwrap();
            let s = jsonschema::validator_for(&c.schema).unwrap();
            for v in &c.values {
                assert!(s.is_valid(v), "{}: S rejects {v}", c.name);
                assert!(sp.is_valid(v), "{}: S' rejects {v}\n{}", c.name, out.schema);
                assert!((c.deserializes)(v), "{}: {v} does not deserialize", c.name);
            }
            let mut all = samples(&out.schema, SEED);
            all.extend(samples(&c.schema, SEED));
            let mut both = 0;
            for smp in all {
                if sp.is_valid(&smp.value) && s.is_valid(&smp.value) {
                    both += 1;
                    assert!(
                        (c.deserializes)(&smp.value),
                        "{}: {} does not deserialize",
                        c.name,
                        smp.value
                    );
                }
            }
            // `[u32; 3]`: each array sample has one item, and S needs three (difference 1).
            assert!(
                both > 0 || c.name == "array_of_3",
                "{}: no sample is accepted by S and S'",
                c.name
            );
        }
    }

    #[test]
    fn flattened_untagged_deny_unknown_fields_reports_the_removed_branch() {
        let c = corpus()
            .into_iter()
            .find(|c| c.name == "flattened_untagged_deny")
            .unwrap();
        assert_eq!(
            transform(&c.schema).unwrap().removed_branches,
            ["/anyOf/0"],
            "{}",
            c.schema
        );
    }

    #[test]
    fn error_corpus_gives_its_keyword() {
        for (name, s, kw) in error_corpus() {
            let e = transform(&s).unwrap_err();
            assert_eq!(e.keyword, kw, "{name}: {e}\n{s}");
        }
    }

    #[test]
    fn transform_is_deterministic() {
        for c in corpus() {
            let a = serde_json::to_vec(&transform(&c.schema).unwrap().schema).unwrap();
            let b = serde_json::to_vec(&transform(&c.schema).unwrap().schema).unwrap();
            assert_eq!(a, b, "{}", c.name);
        }
    }

    #[test]
    fn serde_rejects_its_own_deny_flatten_output() {
        let v = serde_json::to_value(DenyFlatten {
            id: "i".into(),
            k: Kind::U,
        })
        .unwrap();
        assert_eq!(v, json!({"id":"i","kind":"U"}));
        assert!(!de::<DenyFlatten>(&v) && de::<OpenFlatten>(&v));
        // With `Option`, serde reads only the value without the flattened fields (`None`).
        let some = json!({"id":"i","kind":"U"});
        assert!(de::<DenyOptionFlatten>(&json!({"id":"i"})));
        assert!(!de::<DenyOptionFlatten>(&some) && de::<OpenOptionFlatten>(&some));
        assert!(!de::<DenyTwoOptions>(&some) && de::<OpenTwoOptions>(&some));
    }

    #[test]
    fn only_the_twin_and_hand_written_cases_skip_the_own_type() {
        let other: Vec<&str> = corpus()
            .iter()
            .filter(|c| !c.own_type)
            .map(|c| c.name)
            .collect();
        assert_eq!(
            other,
            [
                "deny_unknown_fields_flattened_enum",
                "deny_option_flatten",
                "deny_two_flattened_options",
                "decimal_shape"
            ]
        );
    }

    /// merge.rs `seal` closes a member with `unevaluatedProperties: false` and clears the flag:
    /// the flag sees only the member's own subtree, so the closed member is exact. A later merge
    /// with an `anyOf` member is then not an error. Before the fix, the kept flag gave a false
    /// `unevaluatedProperties` error for these satisfiable inputs.
    #[test]
    fn sealed_member_merges_with_an_any_of_member_exactly() {
        let property = json!({"type":"object","required":["f"],"allOf":[
            {"properties":{"f":{"type":"object","unevaluatedProperties":false}}},
            {"properties":{"f":{"anyOf":[{"type":"object"},{"type":"null"}]}}},
            {"properties":{"f":{"type":"object"}}}]});
        let items = json!({"type":"object","required":["f"],"properties":{"f":{"type":"array",
            "items":{"unevaluatedProperties":false},
            "allOf":[{"items":{"oneOf":[{"type":"object"}]}},{"items":{"type":"object"}}]}}});
        for (s, good, bad) in [
            (property, json!({"f":{}}), json!({"f":{"a":1}})),
            (items, json!({"f":[{}]}), json!({"f":[{"a":1}]})),
        ] {
            let relaxed = relax(&s);
            assert!(jsonschema::is_valid(&relaxed, &good), "{s}");
            assert!(!jsonschema::is_valid(&relaxed, &bad), "{s}");
            let out = transform(&s).unwrap_or_else(|e| panic!("{s}: {e}"));
            check_subset(&out.schema).unwrap();
            assert_equivalent(&s, &out.schema);
            let sp = jsonschema::validator_for(&out.schema).unwrap();
            assert!(sp.is_valid(&good) && !sp.is_valid(&bad), "{}", out.schema);
        }
    }
}
