//! The node model of the closed-schema transform and step 1 (R2.4 step 1).
//!
//! Step 1 reads a raw schema into a [`Node`]. It removes the keywords that the API rejects and
//! does not enforce, it makes one `anyOf` source for each of `anyOf` and `oneOf`, and it reads a
//! node with only annotations as [`Mark::Any`]. It reads these forms as [`Mark::Never`]: `false`,
//! a `not` whose value accepts every value (`true`, `{}` or only annotations), and an empty
//! `enum`, `type`, `anyOf` or `oneOf`. Any other `not` is removed, so the node accepts more than
//! the input (a documented difference). It does not read `$defs` and `definitions`: step 2 reads
//! them from the input root.

use std::collections::{BTreeMap, BTreeSet};

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::error::{frame, Frame, UnsupportedSchema};
use super::input::{decode_fragment, escape};

/// Keywords that step 1 removes from every schema node. The API does not enforce them.
pub(super) const REMOVED_KEYWORDS: [&str; 11] = [
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "maxItems",
    "uniqueItems",
    "not",
    "if",
    "then",
    "else",
];

/// The annotations. Every other keyword is a value keyword.
pub(super) const ANNOTATIONS: [&str; 8] = [
    "title",
    "description",
    "default",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
    "$comment",
];

/// What a node accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mark {
    /// The node accepts what its keywords allow.
    Schema,
    /// The node accepts any value. Only annotations are left.
    Any,
    /// The node accepts no value.
    Never,
}

/// A JSON type name. The variant order is the alphabetical order of the names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum JsonType {
    /// `array`
    Array,
    /// `boolean`
    Boolean,
    /// `integer`
    Integer,
    /// `null`
    Null,
    /// `number`
    Number,
    /// `object`
    Object,
    /// `string`
    String,
}

impl JsonType {
    /// All types, in alphabetical order.
    const ALL: [JsonType; 7] = [
        JsonType::Array,
        JsonType::Boolean,
        JsonType::Integer,
        JsonType::Null,
        JsonType::Number,
        JsonType::Object,
        JsonType::String,
    ];

    /// The JSON Schema name of the type.
    fn name(self) -> &'static str {
        match self {
            JsonType::Array => "array",
            JsonType::Boolean => "boolean",
            JsonType::Integer => "integer",
            JsonType::Null => "null",
            JsonType::Number => "number",
            JsonType::Object => "object",
            JsonType::String => "string",
        }
    }

    /// The type with the JSON Schema name `s`.
    fn from_name(s: &str) -> Option<JsonType> {
        JsonType::ALL.into_iter().find(|t| t.name() == s)
    }
}

/// The value of a `type` keyword.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TypeSet(pub(super) BTreeSet<JsonType>);

impl TypeSet {
    /// Read a `type` value: one type name or an array of type names. Return `None` for an unknown
    /// name or a value of another form.
    pub(super) fn parse(v: &Value) -> Option<TypeSet> {
        let one = |v: &Value| v.as_str().and_then(JsonType::from_name);
        match v {
            Value::String(_) => one(v).map(|t| TypeSet(BTreeSet::from([t]))),
            Value::Array(a) => a.iter().map(one).collect::<Option<_>>().map(TypeSet),
            _ => None,
        }
    }

    /// The types that both sets accept. `number` contains `integer`, so `integer` stays when one
    /// side has `number` and the other side has `integer`.
    pub(super) fn intersect(&self, o: &TypeSet) -> TypeSet {
        let mut out: BTreeSet<JsonType> = self.0.intersection(&o.0).copied().collect();
        let int_in_number = |a: &TypeSet, b: &TypeSet| {
            a.contains(JsonType::Number) && b.contains(JsonType::Integer)
        };
        if int_in_number(self, o) || int_in_number(o, self) {
            out.insert(JsonType::Integer);
        }
        TypeSet(out)
    }

    /// Return `true` when the set has the type `t` (membership only: `number` does not contain
    /// `integer` here).
    pub(super) fn contains(&self, t: JsonType) -> bool {
        self.0.contains(&t)
    }

    /// Return `true` for the empty set. A node with an empty set accepts no value.
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The `type` value: one name as a string, more names as an array in alphabetical order.
    fn to_value(&self) -> Value {
        let mut names: Vec<Value> = self.0.iter().map(|t| Value::from(t.name())).collect();
        if names.len() == 1 {
            names.remove(0)
        } else {
            Value::Array(names)
        }
    }
}

/// A local `$ref`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Ref {
    /// The `$ref` string of the input, for example `#/$defs/My%20Type`.
    pub(super) raw: String,
    /// The decoded pointer, for example `/$defs/My Type`.
    pub(super) target: String,
}

/// One `anyOf` or `oneOf` of the input.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Source {
    /// `"anyOf"` or `"oneOf"`. After step 1 it is the input keyword. It is also the overlap
    /// marker of step 5: `"oneOf"` means that the branches cannot overlap. The `anyOf` that a
    /// distribution makes is `"oneOf"` only when every source of the product was exclusive, so on
    /// a distributed source it is not the input keyword. The output always writes `anyOf`.
    pub(super) keyword: &'static str,
    /// The branches, in input order.
    pub(super) branches: Vec<Node>,
    /// The report pointer of each branch, for a source that step 5 made: the input pointers of
    /// the combination, joined with `" + "`. Empty for an input source: the pointer of a branch is
    /// then its origin. See [`Source::pointer`].
    pub(super) pointers: Vec<String>,
}

impl Source {
    /// The report pointer of the branch `i`.
    pub(super) fn pointer(&self, i: usize) -> &str {
        self.pointers
            .get(i)
            .map_or(self.branches[i].origin.as_str(), String::as_str)
    }
}

/// The `properties` of a node, in input order (spec R2.4, "Property order").
///
/// A node read from the input keeps the order of its `properties` object. A merge keeps the order
/// of the first side, then adds each new name in the order in which it first appears on the
/// other side. Step 3 merges the plain properties before step 5 distributes an `anyOf` source,
/// so the plain properties of all `allOf` members come first, in the order of the members and of
/// first appearance, and the properties of a distributed branch follow them. The order does not
/// depend on `serde_json/preserve_order`: without it, the input map and the output map are sorted
/// anyway. Equality of two maps does not depend on the order.
pub(super) type Properties = IndexMap<String, Node>;

/// One schema node of the transform.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Node {
    /// What the node accepts.
    pub(super) mark: Mark,
    /// The input pointer of the node. The root is `#`.
    pub(super) origin: String,
    /// The `type` keyword. `None` is every type.
    pub(super) types: Option<TypeSet>,
    /// The `properties` keyword, in input order ([`Properties`]).
    pub(super) properties: Option<Properties>,
    /// The `required` keyword.
    pub(super) required: Option<BTreeSet<String>>,
    /// `additionalProperties: false`.
    pub(super) closed: bool,
    /// `unevaluatedProperties: false`.
    pub(super) unevaluated_closed: bool,
    /// Property names that a merge removed. The object must not have them.
    pub(super) forbidden: BTreeSet<String>,
    /// The `items` keyword in the schema form.
    pub(super) items: Option<Box<Node>>,
    /// The `allOf` members.
    pub(super) all_of: Vec<Node>,
    /// The `anyOf` sources. A JSON object holds one `anyOf`; the list holds more until step 5.
    pub(super) any_of: Vec<Source>,
    /// The `$ref`. `Some` only on a plain-ref node (a node with no other keyword).
    pub(super) reference: Option<Ref>,
    /// All other keywords: `const`, `enum`, `pattern`, `format`, limits, annotations and unknown
    /// keywords.
    pub(super) keywords: BTreeMap<String, Value>,
}

impl Node {
    /// A node with the mark `mark` and no keywords.
    fn empty(mark: Mark, origin: &str) -> Node {
        Node {
            mark,
            origin: origin.to_owned(),
            types: None,
            properties: None,
            required: None,
            closed: false,
            unevaluated_closed: false,
            forbidden: BTreeSet::new(),
            items: None,
            all_of: Vec::new(),
            any_of: Vec::new(),
            reference: None,
            keywords: BTreeMap::new(),
        }
    }

    /// A node that accepts any value, with no annotations.
    pub(super) fn any(origin: &str) -> Node {
        Node::empty(Mark::Any, origin)
    }

    /// A node that accepts no value.
    pub(super) fn never(origin: &str) -> Node {
        Node::empty(Mark::Never, origin)
    }

    /// The number of nodes in this subtree, this node included.
    pub(super) fn count(&self) -> usize {
        1 + self
            .properties
            .iter()
            .flat_map(Properties::values)
            .chain(self.items.as_deref())
            .chain(&self.all_of)
            .chain(self.any_of.iter().flat_map(|s| &s.branches))
            .map(Node::count)
            .sum::<usize>()
    }

    /// Return `true` for a leaf node: no object keyword (`properties`, `required`, `closed`,
    /// `unevaluated_closed`, a type set with `object`), no `items` and no `array` type, no `anyOf`
    /// source, no `$ref`, and only leaf `allOf` members. A node without `type` can be a leaf.
    pub(super) fn is_leaf(&self) -> bool {
        self.properties.is_none()
            && self.required.is_none()
            && !self.closed
            && !self.unevaluated_closed
            && self.items.is_none()
            && self.any_of.is_empty()
            && self.reference.is_none()
            && self
                .types
                .as_ref()
                .is_none_or(|t| !t.contains(JsonType::Object) && !t.contains(JsonType::Array))
            && self.all_of.iter().all(Node::is_leaf)
    }

    /// Return `true` when the node has a value keyword: any keyword except the annotations and
    /// the `anyOf` sources. `unevaluated_closed` and a forbidden name count.
    pub(super) fn has_value_keywords(&self) -> bool {
        self.types.is_some()
            || self.properties.is_some()
            || self.required.is_some()
            || self.closed
            || self.unevaluated_closed
            || !self.forbidden.is_empty()
            || self.items.is_some()
            || !self.all_of.is_empty()
            || self.reference.is_some()
            || self
                .keywords
                .keys()
                .any(|k| !ANNOTATIONS.contains(&k.as_str()))
    }

    /// Return `true` when the node has no value keyword and no `anyOf` source.
    pub(super) fn only_annotations(&self) -> bool {
        !self.has_value_keywords() && self.any_of.is_empty()
    }
}

/// Step 1: read the schema `v` at the input pointer `origin` into a [`Node`] (R2.4 step 1).
///
/// `root` is the input root. The root node (`origin` `#` or empty, or `v` is `root`) loses its
/// `$id`; step 0 rejects a non-root `$id`. With `draft07`, a node with `$ref` is a plain-ref node
/// and every keyword beside the `$ref` is ignored.
///
/// # Errors
///
/// Gives `size` when the stack budget of the transform runs out (`Frame`).
pub(super) fn parse(
    root: &Value,
    v: &Value,
    origin: &str,
    draft07: bool,
) -> Result<Node, UnsupportedSchema> {
    let _frame = Frame::enter(frame::PARSE, origin)?;
    let m = match v {
        Value::Bool(true) => return Ok(Node::any(origin)),
        Value::Bool(false) => return Ok(Node::never(origin)),
        Value::Object(m) => m,
        // Not a schema. Step 0 rejects it with the error `schema`; `Never` keeps `parse` from
        // widening it.
        _ => return Ok(Node::never(origin)),
    };
    let base = if origin == "#" { "" } else { origin };

    if draft07 {
        if let Some(r) = plain_ref(m, origin) {
            return Ok(r);
        }
    }

    // Rule 1: the forms that accept no value. `not` of a schema that accepts every value
    // (`true`, `{}`, or only annotations) is `false`. Any other `not` is removed by rule 2.
    let not_false = match m.get("not") {
        Some(Value::Bool(true)) => true,
        Some(Value::Object(n)) => n.keys().all(|k| ANNOTATIONS.contains(&k.as_str())),
        _ => false,
    };
    // An empty `enum`, `type`, `anyOf` or `oneOf` accepts no value. Step 0 rejects the empty
    // `anyOf` and `oneOf`; reading them here keeps `parse` from writing them.
    let empty = |k: &str| {
        m.get(k)
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    };
    if not_false || ["enum", "type", "anyOf", "oneOf"].into_iter().any(empty) {
        return Ok(Node::never(origin));
    }

    let mut m = m.clone();
    // Rule 2: removal.
    for key in REMOVED_KEYWORDS {
        m.remove(key);
    }
    if m.get("minItems")
        .and_then(Value::as_f64)
        .is_some_and(|n| n > 1.0)
    {
        m.remove("minItems");
    }
    for key in ["$schema", "$comment", "$defs", "definitions"] {
        m.remove(key);
    }
    if origin.is_empty() || origin == "#" || std::ptr::eq(v, root) {
        m.remove("$id");
    }

    let mut n = Node::empty(Mark::Schema, origin);

    // Rule 4: a `$ref` with other keywords becomes an `allOf` member; a plain `$ref` stays.
    let ref_member = if m.get("$ref").is_some_and(Value::is_string) {
        let r = plain_ref(&m, origin);
        m.remove("$ref");
        if m.is_empty() {
            return Ok(r.unwrap_or_else(|| Node::any(origin)));
        }
        r
    } else {
        None
    };

    // Rule 5: the closing flags.
    if m.get("additionalProperties") == Some(&Value::Bool(false)) {
        m.remove("additionalProperties");
        n.closed = true;
    }
    if m.get("unevaluatedProperties") == Some(&Value::Bool(false)) {
        m.remove("unevaluatedProperties");
        n.unevaluated_closed = true;
    }

    if let Some(t) = m.get("type").and_then(TypeSet::parse) {
        m.remove("type");
        n.types = Some(t);
    }
    if let Some(Value::Object(props)) = m.get("properties") {
        // Loops, not iterator adapters: an adapter adds frames to each level of the recursion.
        let mut out = Properties::new();
        for (name, s) in props {
            let at = format!("{base}/properties/{}", escape(name));
            out.insert(name.clone(), parse(root, s, &at, draft07)?);
        }
        m.remove("properties");
        n.properties = Some(out);
    }
    if let Some(Value::Array(req)) = m.get("required") {
        if let Some(names) = req
            .iter()
            .map(|r| r.as_str().map(str::to_owned))
            .collect::<Option<BTreeSet<_>>>()
        {
            m.remove("required");
            n.required = Some(names);
        }
    }
    if let Some(items) = m.get("items").filter(|i| i.is_object() || i.is_boolean()) {
        n.items = Some(Box::new(parse(
            root,
            items,
            &format!("{base}/items"),
            draft07,
        )?));
        m.remove("items");
    }
    if let Some(Value::Array(members)) = m.get("allOf") {
        for (i, s) in members.iter().enumerate() {
            let member = parse(root, s, &format!("{base}/allOf/{i}"), draft07)?;
            n.all_of.push(member);
        }
        m.remove("allOf");
    }
    n.all_of.extend(ref_member);
    // Rule 3: `anyOf` first, then `oneOf` (sorted key order).
    for keyword in ["anyOf", "oneOf"] {
        if let Some(Value::Array(branches)) = m.get(keyword) {
            let mut parsed = Vec::with_capacity(branches.len());
            for (i, s) in branches.iter().enumerate() {
                parsed.push(parse(root, s, &format!("{base}/{keyword}/{i}"), draft07)?);
            }
            n.any_of.push(Source {
                keyword,
                branches: parsed,
                pointers: Vec::new(),
            });
            m.remove(keyword);
        }
    }
    n.keywords = m.into_iter().collect();

    // Rule 6: only annotations left.
    if n.only_annotations() {
        n.mark = Mark::Any;
    }
    Ok(n)
}

/// The plain-ref node for the `$ref` of `m`, or `None` when `m` has no string `$ref`.
fn plain_ref(m: &Map<String, Value>, origin: &str) -> Option<Node> {
    let raw = m.get("$ref")?.as_str()?;
    let mut n = Node::empty(Mark::Schema, origin);
    n.reference = Some(Ref {
        raw: raw.to_owned(),
        // Step 0 rejects a ref that does not decode.
        target: decode_fragment(raw).unwrap_or_else(|| raw.to_owned()),
    });
    Some(n)
}

/// Serialize a node to a JSON schema.
///
/// `Never` is `false`. `Any` is its annotations (`{}` when it has none). One `anyOf` source is
/// written as `anyOf`; each further source is written as an `allOf` member `{"anyOf": [...]}`,
/// because a JSON object holds one `anyOf`. A forbidden name is not written.
pub(super) fn to_value(n: &Node) -> Value {
    if n.mark == Mark::Never {
        return Value::Bool(false);
    }
    let mut m: Map<String, Value> = n
        .keywords
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if n.mark == Mark::Any {
        return Value::Object(m);
    }
    if let Some(t) = &n.types {
        m.insert("type".into(), t.to_value());
    }
    if let Some(props) = &n.properties {
        let props = props
            .iter()
            .map(|(k, v)| (k.clone(), to_value(v)))
            .collect();
        m.insert("properties".into(), Value::Object(props));
    }
    if let Some(req) = &n.required {
        m.insert(
            "required".into(),
            req.iter().map(|r| Value::from(r.as_str())).collect(),
        );
    }
    if n.closed {
        m.insert("additionalProperties".into(), Value::Bool(false));
    }
    if n.unevaluated_closed {
        m.insert("unevaluatedProperties".into(), Value::Bool(false));
    }
    if let Some(items) = &n.items {
        m.insert("items".into(), to_value(items));
    }
    let mut all_of: Vec<Value> = n.all_of.iter().map(to_value).collect();
    let mut sources = n
        .any_of
        .iter()
        .map(|s| Value::Array(s.branches.iter().map(to_value).collect()));
    if let Some(first) = sources.next() {
        m.insert("anyOf".into(), first);
    }
    all_of.extend(sources.map(|s| {
        let mut wrap = Map::new();
        wrap.insert("anyOf".into(), s);
        Value::Object(wrap)
    }));
    if !all_of.is_empty() {
        m.insert("allOf".into(), Value::Array(all_of));
    }
    if let Some(r) = &n.reference {
        m.insert("$ref".into(), Value::from(r.raw.as_str()));
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn p(v: Value) -> Node {
        parse(&v, &v, "#", false).unwrap()
    }

    #[test]
    fn step1_never_forms() {
        for v in [
            json!({"not":{},"description":"x"}),
            json!(false),
            json!({"enum":[]}),
        ] {
            assert_eq!(p(v.clone()).mark, Mark::Never, "{v}");
        }
    }

    #[test]
    fn step1_any_forms() {
        for v in [
            json!(true),
            json!({}),
            json!({"description":"d"}),
            json!({"default":null}),
            json!({"title":"t","examples":[1],"deprecated":true,"readOnly":true,"writeOnly":false}),
        ] {
            assert_eq!(p(v.clone()).mark, Mark::Any, "{v}");
        }
    }

    #[test]
    fn step1_removes_limits_schema_comment_and_root_id() {
        let v = json!({"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"urn:x","$comment":"c",
            "type":"integer","minimum":1,"maximum":2,"exclusiveMinimum":0,"exclusiveMaximum":3,"multipleOf":1});
        assert_eq!(to_value(&p(v)), json!({"type":"integer"}));
    }

    #[test]
    fn step1_min_items_above_one_removed() {
        assert_eq!(
            to_value(&p(
                json!({"type":"array","items":{"type":"string"},"minItems":2,"maxItems":3,"uniqueItems":true})
            )),
            json!({"type":"array","items":{"type":"string"}})
        );
        assert_eq!(
            to_value(&p(
                json!({"type":"array","items":{"type":"string"},"minItems":1})
            )),
            json!({"type":"array","items":{"type":"string"},"minItems":1})
        );
    }

    #[test]
    fn step1_not_with_content_is_removed() {
        assert_eq!(
            to_value(&p(
                json!({"type":"integer","format":"int32","not":{"const":0}})
            )),
            json!({"type":"integer","format":"int32"})
        );
    }

    #[test]
    fn step1_one_of_beside_any_of_gives_two_sources() {
        let n = p(json!({"anyOf":[{"type":"string"}],"oneOf":[{"type":"null"}]}));
        assert_eq!(
            n.any_of.iter().map(|s| s.keyword).collect::<Vec<_>>(),
            ["anyOf", "oneOf"]
        );
        assert_eq!(n.any_of[1].branches[0].origin, "/oneOf/0");
    }

    #[test]
    fn step1_ref_with_siblings_becomes_all_of_member() {
        let n = p(json!({"$ref":"#/$defs/A","description":"field"}));
        assert_eq!(n.all_of.len(), 1);
        assert_eq!(n.all_of[0].reference.as_ref().unwrap().target, "/$defs/A");
        assert_eq!(n.keywords["description"], json!("field"));
        assert!(n.reference.is_none());
        assert_eq!(n.mark, Mark::Schema);
    }

    #[test]
    fn step1_draft07_ignores_keywords_beside_ref() {
        let root = json!({"$schema":"http://json-schema.org/draft-07/schema#"});
        let n = parse(
            &root,
            &json!({"$ref":"#/definitions/A","type":"string"}),
            "/properties/a",
            true,
        )
        .unwrap();
        assert!(
            n.reference.is_some()
                && n.keywords.is_empty()
                && n.types.is_none()
                && n.all_of.is_empty()
        );
    }

    #[test]
    fn step1_unevaluated_false_sets_flag() {
        assert!(p(json!({"type":"object","unevaluatedProperties":false})).unevaluated_closed);
    }

    #[test]
    fn step1_keeps_unknown_keywords() {
        let v = json!({"type":"string","format":"date","x-custom":1});
        assert_eq!(to_value(&p(v.clone())), v);
    }

    #[test]
    fn typeset_intersection_number_contains_integer() {
        let t = |v: Value| TypeSet::parse(&v).unwrap();
        assert_eq!(
            t(json!("number")).intersect(&t(json!("integer"))),
            t(json!("integer"))
        );
        assert_eq!(
            t(json!(["number", "string"])).intersect(&t(json!(["integer", "null"]))),
            t(json!("integer"))
        );
        assert!(t(json!("string"))
            .intersect(&t(json!("integer")))
            .is_empty());
    }

    #[test]
    fn decimal_type_array_is_written_in_alphabetical_order() {
        // R2.1 case 43
        let v = json!({"type":["string","number"],"pattern":"^-?[0-9]+(\\.[0-9]+)?$"});
        assert_eq!(
            to_value(&p(v)),
            json!({"type":["number","string"],"pattern":"^-?[0-9]+(\\.[0-9]+)?$"})
        );
    }

    // Tests added beyond the brief.

    #[test]
    fn step1_additional_properties_false_sets_closed_and_round_trips() {
        let v = json!({"type":"object","properties":{"a/b":{"type":"string"}},
            "required":["a/b"],"additionalProperties":false});
        let n = p(v.clone());
        assert!(n.closed);
        assert_eq!(
            n.properties.as_ref().unwrap()["a/b"].origin,
            "/properties/a~1b"
        );
        assert_eq!(to_value(&n), v);
    }

    #[test]
    fn step1_plain_ref_gives_only_reference() {
        let n = p(json!({"$ref":"#/$defs/My%20Type"}));
        assert_eq!(n.mark, Mark::Schema);
        let r = n.reference.as_ref().unwrap();
        assert_eq!(
            (r.raw.as_str(), r.target.as_str()),
            ("#/$defs/My%20Type", "/$defs/My Type")
        );
        assert!(n.keywords.is_empty() && n.all_of.is_empty());
        assert_eq!(to_value(&n), json!({"$ref":"#/$defs/My%20Type"}));
    }

    #[test]
    fn step1_ref_beside_all_of_is_the_last_member() {
        let n = p(json!({"allOf":[{"type":"object"}],"$ref":"#/$defs/A"}));
        assert_eq!(n.all_of.len(), 2);
        assert_eq!(n.all_of[0].origin, "/allOf/0");
        assert!(n.all_of[1].reference.is_some());
        assert_eq!(n.all_of[1].origin, "#");
    }

    #[test]
    fn step1_defs_are_not_parsed_and_non_root_id_stays() {
        let v = json!({"type":"object","$defs":{"A":{"type":"string"}},"definitions":{"B":{}}});
        assert_eq!(to_value(&p(v)), json!({"type":"object"}));
        let root = json!({});
        let n = parse(
            &root,
            &json!({"$id":"urn:y","type":"string"}),
            "/properties/a",
            false,
        )
        .unwrap();
        assert_eq!(n.keywords["$id"], json!("urn:y"));
    }

    #[test]
    fn step1_never_and_any_serialize() {
        assert_eq!(to_value(&p(json!({"not":{}}))), json!(false));
        assert_eq!(to_value(&p(json!(true))), json!({}));
        assert_eq!(to_value(&p(json!({"minimum":1}))), json!({}));
        assert_eq!(
            to_value(&p(json!({"description":"d","$comment":"c"}))),
            json!({"description":"d"})
        );
    }

    #[test]
    fn step1_not_that_accepts_everything_is_never() {
        for v in [
            json!({"not":true}),
            json!({"not":{"description":"x","$comment":"c"},"title":"t"}),
            json!({"type":"string","not":{"title":"t"}}),
        ] {
            assert_eq!(p(v.clone()).mark, Mark::Never, "{v}");
        }
        // Any other `not` is removed.
        assert_eq!(
            to_value(&p(json!({"type":"string","not":{"minimum":1}}))),
            json!({"type":"string"})
        );
        assert_eq!(
            to_value(&p(json!({"type":"string","not":false}))),
            json!({"type":"string"})
        );
    }

    #[test]
    fn step1_empty_type_is_never() {
        assert_eq!(p(json!({"type":[]})).mark, Mark::Never);
        assert_eq!(
            to_value(&p(json!({"type":[],"description":"d"}))),
            json!(false)
        );
    }

    #[test]
    fn step1_empty_composition_is_not_written() {
        // Step 0 rejects these; `parse` alone still does not write the empty forms.
        assert_eq!(p(json!({"type":"string","anyOf":[]})).mark, Mark::Never);
        assert_eq!(p(json!({"type":"string","oneOf":[]})).mark, Mark::Never);
        assert_eq!(
            to_value(&p(json!({"type":"string","allOf":[]}))),
            json!({"type":"string"})
        );
    }

    #[test]
    fn step1_non_schema_value_is_never_not_any() {
        assert_eq!(p(json!(5)).mark, Mark::Never);
        let n = p(json!({"properties":{"a":"x"}}));
        assert_eq!(n.properties.as_ref().unwrap()["a"].mark, Mark::Never);
    }

    #[test]
    fn step1_not_empty_beside_value_keywords_is_never() {
        assert_eq!(p(json!({"type":"string","not":{}})).mark, Mark::Never);
    }

    #[test]
    fn step1_children_get_input_pointers() {
        let n = p(json!({"properties":{"a":{"items":{"anyOf":[{"type":"null"}]}}}}));
        let a = &n.properties.as_ref().unwrap()["a"];
        assert_eq!(a.origin, "/properties/a");
        let items = a.items.as_ref().unwrap();
        assert_eq!(items.origin, "/properties/a/items");
        assert_eq!(
            items.any_of[0].branches[0].origin,
            "/properties/a/items/anyOf/0"
        );
    }

    #[test]
    fn two_sources_serialize_as_any_of_and_all_of_member() {
        let v = json!({"anyOf":[{"type":"string"}],"oneOf":[{"type":"null"}]});
        assert_eq!(
            to_value(&p(v)),
            json!({"anyOf":[{"type":"string"}],"allOf":[{"anyOf":[{"type":"null"}]}]})
        );
    }

    #[test]
    fn typeset_parse_and_contains() {
        assert!(TypeSet::parse(&json!("nope")).is_none());
        assert!(TypeSet::parse(&json!(["string", 1])).is_none());
        assert!(TypeSet::parse(&json!(1)).is_none());
        let t = TypeSet::parse(&json!(["object", "null"])).unwrap();
        assert!(t.contains(JsonType::Object) && t.contains(JsonType::Null));
        assert!(!t.contains(JsonType::String) && !t.is_empty());
        let all = [
            JsonType::Array,
            JsonType::Boolean,
            JsonType::Integer,
            JsonType::Null,
            JsonType::Number,
            JsonType::Object,
            JsonType::String,
        ];
        let every = TypeSet::parse(&json!([
            "array", "boolean", "integer", "null", "number", "object", "string"
        ]))
        .unwrap();
        assert!(all.iter().all(|t| every.contains(*t)));
    }

    #[test]
    fn node_count_counts_every_node() {
        let n = p(
            json!({"properties":{"a":{"type":"string"},"b":{"items":{"type":"null"}}},
            "allOf":[{"type":"object"}],"anyOf":[{},{"type":"null"}],"$ref":"#/$defs/A"}),
        );
        // root, a, b, b/items, allOf/0, the ref member, anyOf/0, anyOf/1
        assert_eq!(n.count(), 8);
        assert_eq!(Node::any("#").count(), 1);
    }

    #[test]
    fn node_is_leaf() {
        for v in [
            json!({"type":"string","format":"date"}),
            json!({"pattern":"x"}),
            json!({"enum":[1]}),
        ] {
            assert!(p(v.clone()).is_leaf(), "{v}");
        }
        for v in [
            json!({"type":"object"}),
            json!({"type":"array"}),
            json!({"type":["string","object"]}),
            json!({"properties":{}}),
            json!({"required":["a"]}),
            json!({"type":"string","additionalProperties":false}),
            json!({"type":"string","unevaluatedProperties":false}),
            json!({"items":{"type":"string"}}),
            json!({"anyOf":[{"type":"string"}]}),
            json!({"$ref":"#/$defs/A"}),
            json!({"allOf":[{"type":"object"}]}),
        ] {
            assert!(!p(v.clone()).is_leaf(), "{v}");
        }
    }

    #[test]
    fn node_has_value_keywords() {
        assert!(!p(json!({"description":"d","anyOf":[{"type":"string"}]})).has_value_keywords());
        for v in [
            json!({"type":"string"}),
            json!({"format":"date"}),
            json!({"required":["a"]}),
            json!({"type":"object","unevaluatedProperties":false}),
            json!({"allOf":[{"type":"string"}]}),
        ] {
            assert!(p(v.clone()).has_value_keywords(), "{v}");
        }
        let mut n = Node::any("#");
        n.mark = Mark::Schema;
        n.forbidden.insert("x".into());
        assert!(n.has_value_keywords());
    }

    #[test]
    fn any_and_never_constructors() {
        let a = Node::any("/a");
        let n = Node::never("/b");
        assert_eq!((a.mark, a.origin.as_str()), (Mark::Any, "/a"));
        assert_eq!((n.mark, n.origin.as_str()), (Mark::Never, "/b"));
        assert_eq!(to_value(&n), json!(false));
    }

    #[test]
    fn constants_are_fixed() {
        assert_eq!(
            ANNOTATIONS,
            [
                "title",
                "description",
                "default",
                "examples",
                "deprecated",
                "readOnly",
                "writeOnly",
                "$comment"
            ]
        );
        assert_eq!(REMOVED_KEYWORDS.len(), 11);
    }
}
