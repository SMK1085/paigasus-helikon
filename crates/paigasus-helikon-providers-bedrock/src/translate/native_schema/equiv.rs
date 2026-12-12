//! Test harness: the equivalence check of R2.8 (property 2 of R2.3).
//!
//! [`assert_equivalent`] compares the output S' with `relax(S)`, the input with differences 1 and 2
//! of R2.3 applied. It validates sample values with the `jsonschema` crate (JSON Schema 2020-12).
//! [`samples`] makes the values: one valid candidate for each `anyOf` or `oneOf` branch, each
//! optional property present and absent, and mutations of these candidates.
//!
//! The checks, for each sample `v`:
//!
//! 1. S' accepts `v` only when `relax(S)` accepts `v` (S' never accepts more).
//! 2. A `Valid` sample gets the same verdict from S' and `relax(S)`.
//! 3. When `closed(relax(S))` accepts `v`, S' accepts `v`. `closed` applies differences 3 and 4:
//!    it adds `type: "object"` to each node with object keywords and no `type`, and
//!    `unevaluatedProperties: false` to the root and to each property and `items` schema. Under
//!    JSON Schema 2020-12, `unevaluatedProperties` sees the properties of the `allOf` members, the
//!    successful `anyOf` branches and the `$ref` target, so it closes the object after the merge.
//!    A mutation can make a value that `relax(S)` accepts through an open branch with an
//!    undeclared property (difference 3); this check lets that difference pass and no other.
//!
//! Then each `anyOf` branch of S' must accept at least one `Valid` sample at its own position (see
//! [`assert_every_branch_is_reached`]).

use std::collections::BTreeSet;

use serde_json::{json, Map, Value};

use super::input::{decode_fragment, escape};
use super::node::{ANNOTATIONS, REMOVED_KEYWORDS};

/// The seed of the sample generator.
pub(crate) const SEED: u64 = 0x5EED_0848;

/// The most valid candidates for one schema.
const CAP: usize = 256;

/// The most valid candidates that [`samples`] mutates. No spec or brief gives this number: it is
/// a cost limit of this harness (Task 10). Each candidate gives about 4 mutants per sub-value, and
/// 48 keeps the harness tests near 0.1 s in a debug build. The candidates are interleaved, so the
/// first ones hold one candidate of each branch; the largest corpus case has 12 branches.
const MUTATED: usize = 48;

/// The most `$ref` expansions on one generator path (a recursive type stops here).
const MAX_DEPTH: usize = 24;

/// Apply differences 1 and 2 of R2.3 to `s`: remove `REMOVED_KEYWORDS` and `minItems` greater than
/// 1, and rename `oneOf` to `anyOf`. A node with both gets an `allOf` member with the `oneOf`
/// branches. A node whose `not` accepts every value (`true`, `{}` or only annotations) is `false`,
/// as in step 1 (this is exact). The walk visits every schema position, also inside `$defs`, and
/// never the values of `const`, `enum`, `default` and `examples`.
pub(crate) fn relax(s: &Value) -> Value {
    let Value::Object(m) = s else {
        return s.clone();
    };
    let not_false = match m.get("not") {
        Some(Value::Bool(true)) => true,
        Some(Value::Object(n)) => n.keys().all(|k| ANNOTATIONS.contains(&k.as_str())),
        _ => false,
    };
    if not_false {
        return Value::Bool(false);
    }
    let mut out = Map::new();
    for (k, v) in m {
        if REMOVED_KEYWORDS.contains(&k.as_str()) {
            continue;
        }
        if k == "minItems" && v.as_f64().is_some_and(|n| n > 1.0) {
            continue;
        }
        out.insert(k.clone(), map_subschemas(k, v, relax));
    }
    if let Some(one_of) = out.remove("oneOf") {
        if out.contains_key("anyOf") {
            let member = json!({ "anyOf": one_of });
            match out.get_mut("allOf") {
                Some(Value::Array(a)) => a.push(member),
                _ => {
                    out.insert("allOf".into(), json!([member]));
                }
            }
        } else {
            out.insert("anyOf".into(), one_of);
        }
    }
    Value::Object(out)
}

/// Apply `f` to each subschema of the keyword `k` with the value `v`. Other keywords are copied.
fn map_subschemas(k: &str, v: &Value, f: impl Fn(&Value) -> Value) -> Value {
    match (k, v) {
        (
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas",
            Value::Object(m),
        ) => Value::Object(m.iter().map(|(n, s)| (n.clone(), f(s))).collect()),
        ("allOf" | "anyOf" | "oneOf" | "prefixItems" | "items", Value::Array(a)) => {
            Value::Array(a.iter().map(&f).collect())
        }
        (
            "items"
            | "additionalProperties"
            | "unevaluatedProperties"
            | "propertyNames"
            | "contains"
            | "additionalItems"
            | "unevaluatedItems"
            | "not"
            | "if"
            | "then"
            | "else",
            _,
        ) => f(v),
        _ => v.clone(),
    }
}

/// Differences 3 and 4 of R2.3 applied to `relax(S)`; see the module documentation.
fn closed(s: &Value, position: bool) -> Value {
    let Value::Object(m) = s else {
        return s.clone();
    };
    let mut out = Map::new();
    for (k, v) in m {
        let v = match (k.as_str(), v) {
            ("properties", Value::Object(p)) => Value::Object(
                p.iter()
                    .map(|(n, s)| (n.clone(), closed(s, true)))
                    .collect(),
            ),
            ("items", Value::Object(_)) => closed(v, true),
            ("allOf" | "anyOf" | "oneOf", Value::Array(a)) => {
                Value::Array(a.iter().map(|s| closed(s, false)).collect())
            }
            ("$defs" | "definitions", Value::Object(d)) => Value::Object(
                d.iter()
                    .map(|(n, s)| (n.clone(), closed(s, false)))
                    .collect(),
            ),
            _ => v.clone(),
        };
        out.insert(k.clone(), v);
    }
    let object_keywords = ["properties", "required", "additionalProperties"]
        .iter()
        .any(|k| out.contains_key(*k));
    if object_keywords && !out.contains_key("type") {
        out.insert("type".into(), json!("object"));
    }
    if position && !out.contains_key("unevaluatedProperties") {
        out.insert("unevaluatedProperties".into(), Value::Bool(false));
    }
    Value::Object(out)
}

/// The class of a sample (R2.8, equivalence checks 1 and 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// A candidate made from the declared keywords; it is valid when the generator guessed right.
    Valid,
    /// A valid candidate with one property removed (at any depth).
    RequiredRemoved,
    /// A valid candidate with one string (a `const` tag among them) changed to `"__wrong__"`.
    WrongTag,
    /// A valid candidate with one value of a wrong type.
    WrongScalar,
    /// A valid candidate with one value (or the whole value) changed to `null`.
    Null,
    /// A valid candidate with `"__extra__": 1` added to one object (difference 3).
    ExtraProperty,
    /// A valid candidate with one object changed to `"x"` (difference 4).
    NonObject,
}

/// One sample value with its class.
#[derive(Debug, Clone)]
pub(crate) struct Sample {
    /// The value.
    pub(crate) value: Value,
    /// How the value was made.
    pub(crate) class: Class,
}

/// The sample values of `s`: the valid candidates, then their mutations. `seed` selects the
/// optional subsets.
pub(crate) fn samples(s: &Value, seed: u64) -> Vec<Sample> {
    let mut g = Gen {
        root: s,
        rng: seed | 1,
    };
    let valid = g.gen(vec![s.clone()], 0);
    let mut out: Vec<Sample> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push = |value: Value, class: Class, out: &mut Vec<Sample>| {
        if seen.insert(value.to_string()) {
            out.push(Sample { value, class });
        }
    };
    for v in &valid {
        push(v.clone(), Class::Valid, &mut out);
    }
    for v in valid.iter().take(MUTATED) {
        for (value, class) in mutations(v) {
            push(value, class, &mut out);
        }
    }
    out
}

/// Every mutation of `v` (R2.8, equivalence check 2).
fn mutations(v: &Value) -> Vec<(Value, Class)> {
    let mut paths = Vec::new();
    collect_paths(v, &mut Vec::new(), &mut paths);
    let mut out = Vec::new();
    for path in paths {
        let at = get(v, &path);
        let mut put = |new: Value, class: Class| {
            let mut w = v.clone();
            *get_mut(&mut w, &path) = new;
            out.push((w, class));
        };
        match at {
            Value::Object(m) => {
                for k in m.keys() {
                    let mut r = m.clone();
                    r.remove(k);
                    put(Value::Object(r), Class::RequiredRemoved);
                }
                let mut e = m.clone();
                e.insert("__extra__".into(), json!(1));
                put(Value::Object(e), Class::ExtraProperty);
                put(json!("x"), Class::NonObject);
            }
            Value::String(_) => {
                put(json!("__wrong__"), Class::WrongTag);
                put(json!(1), Class::WrongScalar);
            }
            Value::Number(_) | Value::Bool(_) | Value::Array(_) => {
                put(json!("a"), Class::WrongScalar);
            }
            Value::Null => put(json!("a"), Class::WrongScalar),
        }
        if !at.is_null() {
            put(Value::Null, Class::Null);
        }
    }
    out
}

/// One step of a path into a value.
#[derive(Clone)]
enum Step {
    Key(String),
    Index(usize),
}

fn collect_paths(v: &Value, at: &mut Vec<Step>, out: &mut Vec<Vec<Step>>) {
    out.push(at.clone());
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                at.push(Step::Key(k.clone()));
                collect_paths(x, at, out);
                at.pop();
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                at.push(Step::Index(i));
                collect_paths(x, at, out);
                at.pop();
            }
        }
        _ => {}
    }
}

fn get<'v>(v: &'v Value, path: &[Step]) -> &'v Value {
    path.iter().fold(v, |v, s| match s {
        Step::Key(k) => &v[k.as_str()],
        Step::Index(i) => &v[*i],
    })
}

fn get_mut<'v>(v: &'v mut Value, path: &[Step]) -> &'v mut Value {
    path.iter().fold(v, |v, s| match s {
        Step::Key(k) => &mut v[k.as_str()],
        Step::Index(i) => &mut v[*i],
    })
}

/// The candidate generator. It reads a conjunction of schemas (the `allOf` members, the own
/// keywords and the `$ref` targets of a node) and makes values from the declared keywords.
struct Gen<'a> {
    root: &'a Value,
    rng: u64,
}

impl Gen<'_> {
    /// A xorshift step.
    fn next(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    /// The candidates of the conjunction `conj`.
    fn gen(&mut self, conj: Vec<Value>, depth: usize) -> Vec<Value> {
        if depth > MAX_DEPTH {
            return Vec::new();
        }
        // Flatten the `$ref` targets and the `allOf` members into one list of keyword maps.
        let mut parts: Vec<Map<String, Value>> = Vec::new();
        let mut queue: Vec<Value> = conj;
        let mut i = 0;
        let mut refs = 0;
        while i < queue.len() {
            let v = queue[i].clone();
            i += 1;
            let mut m = match v {
                Value::Bool(true) => continue,
                Value::Object(m) => m,
                _ => return Vec::new(),
            };
            match m.get("not") {
                Some(Value::Bool(true)) => return Vec::new(),
                Some(Value::Object(n)) if n.keys().all(|k| ANNOTATIONS.contains(&k.as_str())) => {
                    return Vec::new()
                }
                _ => {}
            }
            if let Some(Value::String(r)) = m.remove("$ref") {
                refs += 1;
                if refs > MAX_DEPTH {
                    return Vec::new();
                }
                match decode_fragment(&r).and_then(|p| self.root.pointer(&p).cloned()) {
                    Some(t) => queue.push(t),
                    None => return Vec::new(),
                }
            }
            if let Some(Value::Array(members)) = m.remove("allOf") {
                queue.extend(members);
            }
            parts.push(m);
        }

        // The first `anyOf` or `oneOf` source: one candidate list for each branch.
        for (idx, p) in parts.iter().enumerate() {
            for kw in ["anyOf", "oneOf"] {
                if let Some(Value::Array(branches)) = p.get(kw) {
                    let branches = branches.clone();
                    let mut rest = parts.clone();
                    rest[idx].remove(kw);
                    let lists = branches
                        .into_iter()
                        .map(|b| {
                            let mut c: Vec<Value> =
                                rest.iter().cloned().map(Value::Object).collect();
                            c.push(b);
                            self.gen(c, depth + 1)
                        })
                        .collect();
                    return interleave(lists);
                }
            }
        }
        self.leaf(&parts, depth)
    }

    /// The candidates of a conjunction without `anyOf`, `oneOf`, `allOf` and `$ref`.
    fn leaf(&mut self, parts: &[Map<String, Value>], depth: usize) -> Vec<Value> {
        if let Some(c) = parts.iter().find_map(|p| p.get("const")) {
            return vec![c.clone()];
        }
        if let Some(Value::Array(e)) = parts.iter().find_map(|p| p.get("enum")) {
            return e.iter().take(4).cloned().collect();
        }
        let all = [
            "object", "array", "string", "integer", "number", "boolean", "null",
        ];
        let mut types: Vec<&str> = all.to_vec();
        let mut typed = false;
        for p in parts {
            let set: Vec<&str> = match p.get("type") {
                Some(Value::String(t)) => vec![t.as_str()],
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
                _ => continue,
            };
            typed = true;
            types.retain(|t| set.contains(t) || (*t == "integer" && set.contains(&"number")));
        }
        if !typed {
            let has = |ks: &[&str]| parts.iter().any(|p| ks.iter().any(|k| p.contains_key(*k)));
            types = if has(&["properties", "required", "additionalProperties"]) {
                vec!["object"]
            } else if has(&["items"]) {
                vec!["array"]
            } else {
                vec!["string", "integer", "number", "boolean", "null"]
            };
        }
        let mut lists = Vec::new();
        for t in types {
            lists.push(match t {
                "object" => self.object(parts, depth),
                "array" => {
                    let items: Vec<Value> = parts
                        .iter()
                        .filter_map(|p| p.get("items"))
                        .filter(|i| !i.is_array())
                        .cloned()
                        .collect();
                    let cands = if items.is_empty() {
                        vec![json!("a")]
                    } else {
                        self.gen(items, depth + 1)
                    };
                    cands.into_iter().map(|c| json!([c])).collect()
                }
                "string" => {
                    if parts.iter().any(|p| p.contains_key("pattern")) {
                        vec![json!("a"), json!("1")]
                    } else {
                        vec![json!("a")]
                    }
                }
                "integer" => vec![json!(1)],
                "number" => vec![json!(1.5)],
                "boolean" => vec![json!(true)],
                _ => vec![Value::Null],
            });
        }
        interleave(lists)
    }

    /// The object candidates of a conjunction: each optional property present and absent, and
    /// each candidate of each property.
    fn object(&mut self, parts: &[Map<String, Value>], depth: usize) -> Vec<Value> {
        let mut schemas: Vec<(String, Vec<Value>)> = Vec::new();
        let mut required: Vec<String> = Vec::new();
        for p in parts {
            if let Some(Value::Object(props)) = p.get("properties") {
                for (name, s) in props {
                    match schemas.iter_mut().find(|(n, _)| n == name) {
                        Some((_, list)) => list.push(s.clone()),
                        None => schemas.push((name.clone(), vec![s.clone()])),
                    }
                }
            }
            if let Some(Value::Array(r)) = p.get("required") {
                for n in r.iter().filter_map(Value::as_str) {
                    if !required.iter().any(|x| x == n) {
                        required.push(n.to_owned());
                    }
                }
            }
        }
        let mut cands: Vec<(String, Vec<Value>)> = Vec::new();
        for (name, conj) in schemas {
            let c = self.gen(conj, depth + 1);
            cands.push((name, c));
        }
        // A required name that no part declares stays out: the value is then not valid, as under
        // the closed form (a value with an undeclared name is difference 3, not a valid sample).
        let is_required = |n: &str| required.iter().any(|r| r == n);
        if cands.iter().any(|(n, c)| c.is_empty() && is_required(n)) {
            return Vec::new();
        }
        let optional: Vec<usize> = (0..cands.len())
            .filter(|&i| !is_required(&cands[i].0) && !cands[i].1.is_empty())
            .collect();
        let build =
            |present: &[usize], cands: &[(String, Vec<Value>)], over: Option<(usize, &Value)>| {
                let mut m = Map::new();
                for (i, (n, c)) in cands.iter().enumerate() {
                    if is_required(n) || present.contains(&i) {
                        let v = match over {
                            Some((j, v)) if j == i => v.clone(),
                            _ => c[0].clone(),
                        };
                        m.insert(n.clone(), v);
                    }
                }
                Value::Object(m)
            };
        // Group 0: the optional subsets (none, all, each one alone, and seeded subsets).
        let mut subsets: Vec<Vec<usize>> = vec![Vec::new(), optional.clone()];
        subsets.extend(optional.iter().map(|&i| vec![i]));
        for _ in 0..4 {
            let bits = self.next();
            subsets.push(
                optional
                    .iter()
                    .enumerate()
                    .filter(|(k, _)| bits >> (k % 64) & 1 == 1)
                    .map(|(_, &i)| i)
                    .collect(),
            );
        }
        let mut lists = vec![subsets
            .iter()
            .map(|s| build(s, &cands, None))
            .collect::<Vec<_>>()];
        // One group per property: each of its candidates, with only the required properties.
        for (i, (_, c)) in cands.iter().enumerate() {
            lists.push(
                c.iter()
                    .map(|v| build(&[i], &cands, Some((i, v))))
                    .collect(),
            );
        }
        interleave(lists)
    }
}

/// Take one value from each list in turn, without duplicates, up to [`CAP`] values. Each
/// non-empty list thus gives at least one value when there are at most [`CAP`] lists.
fn interleave(lists: Vec<Vec<Value>>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let longest = lists.iter().map(Vec::len).max().unwrap_or(0);
    for k in 0..longest {
        for l in &lists {
            if let Some(v) = l.get(k) {
                if out.len() < CAP && seen.insert(v.to_string()) {
                    out.push(v.clone());
                }
            }
        }
    }
    out
}

/// Compile a schema for the harness.
fn compile(s: &Value, what: &str) -> jsonschema::Validator {
    jsonschema::validator_for(s).unwrap_or_else(|e| panic!("{what} does not compile: {e}\n{s}"))
}

/// Assert property 2 of R2.3 for the input `s` and the output `s_prime`; see the module
/// documentation.
///
/// # Panics
///
/// Panics with the first sample that breaks a check.
pub(crate) fn assert_equivalent(s: &Value, s_prime: &Value) {
    let relaxed = relax(s);
    let r = compile(&relaxed, "relax(S)");
    let c = compile(&closed(&relaxed, true), "closed(relax(S))");
    let p = compile(s_prime, "S'");
    let mut all = samples(s, SEED);
    all.extend(samples(s_prime, SEED));
    for smp in &all {
        let v = &smp.value;
        let (in_r, in_p, in_c) = (r.is_valid(v), p.is_valid(v), c.is_valid(v));
        assert!(
            !in_p || in_r,
            "S' accepts {v} ({:?}) but relax(S) rejects it\nS = {s}\nS' = {s_prime}",
            smp.class
        );
        if smp.class == Class::Valid {
            assert_eq!(
                in_r, in_p,
                "relax(S) and S' differ on the valid sample {v}\nS = {s}\nS' = {s_prime}"
            );
        }
        assert!(
            !in_c || in_p,
            "closed(relax(S)) accepts {v} ({:?}) but S' rejects it\nS = {s}\nS' = {s_prime}",
            smp.class
        );
    }
    let valid: Vec<&Value> = all
        .iter()
        .filter(|x| x.class == Class::Valid)
        .map(|x| &x.value)
        .collect();
    assert_every_branch_is_reached(s_prime, &valid);
}

/// Assert that each `anyOf` branch of S' accepts at least one of `valid` at its own position.
///
/// For the `anyOf` node at the pointer `P` and its branch `i`, a value `v` is a witness when S'
/// with the node at `P` replaced by branch `i` accepts `v`, and S' with the node at `P` replaced by
/// `false` rejects `v`. The second schema shows that every accepting path of `v` passes the node.
///
/// A node inside a kept `$defs` entry has one use site for each `$ref` to the entry. A sample
/// puts one value at each use site, so one value cannot select the same branch at every use site.
/// For such a node the check replaces one use site at a time. The use site gets a copy of the
/// entry with the node replaced by branch `i` (or by `false`). The other use sites keep the entry.
/// Branch `i` is reached when some use site has a witness.
///
/// # Panics
///
/// Panics with the pointer and the index of a branch without a witness.
pub(crate) fn assert_every_branch_is_reached(s_prime: &Value, valid: &[&Value]) {
    let mut pointers = Vec::new();
    any_of_pointers(s_prime, String::new(), &mut pointers);
    for at in pointers {
        let branches = s_prime.pointer(&at).unwrap()["anyOf"]
            .as_array()
            .unwrap()
            .clone();
        let sites = use_sites(s_prime, &at);
        let blocked: Vec<_> = sites
            .iter()
            .map(|site| {
                compile(
                    &replace_node(s_prime, &at, site.as_deref(), &Value::Bool(false)),
                    "S' without a node",
                )
            })
            .collect();
        for (i, b) in branches.into_iter().enumerate() {
            let reached = sites.iter().zip(&blocked).any(|(site, blocked)| {
                let only = compile(
                    &replace_node(s_prime, &at, site.as_deref(), &b),
                    "S' with one branch",
                );
                valid
                    .iter()
                    .any(|v| only.is_valid(v) && !blocked.is_valid(v))
            });
            assert!(
                reached,
                "no valid sample reaches branch {i} of the anyOf at '{at}'\nS' = {s_prime}"
            );
        }
    }
}

/// The use sites for the node at `at`: `None` for a node outside `$defs`, else the pointer of
/// each `$ref` to the entry that holds the node. An entry without a use site gives `None`.
fn use_sites(s_prime: &Value, at: &str) -> Vec<Option<String>> {
    let segments: Vec<&str> = at.split('/').collect();
    if segments.len() >= 3 && matches!(segments[1], "$defs" | "definitions") {
        let entry = segments[..3].join("/");
        let mut uses = Vec::new();
        ref_pointers(s_prime, String::new(), &entry, &mut uses);
        if !uses.is_empty() {
            return uses.into_iter().map(Some).collect();
        }
    }
    vec![None]
}

/// S' with the node at `at` replaced by `node`. With a `site`, only that `$ref` is replaced, by
/// a copy of the entry that holds the node, and the copy has `node` at the node position.
fn replace_node(s_prime: &Value, at: &str, site: Option<&str>, node: &Value) -> Value {
    let mut out = s_prime.clone();
    let Some(site) = site else {
        *out.pointer_mut(at).unwrap() = node.clone();
        return out;
    };
    let cut = at.match_indices('/').nth(2).map_or(at.len(), |(n, _)| n);
    let mut copy = s_prime.pointer(&at[..cut]).unwrap().clone();
    if cut == at.len() {
        copy = node.clone();
    } else {
        *copy.pointer_mut(&at[cut..]).unwrap() = node.clone();
    }
    *out.pointer_mut(site).unwrap() = copy;
    out
}

/// The pointers of the objects in `s` with a `$ref` to the entry at the pointer `entry`, through
/// the schema positions of S'.
fn ref_pointers(s: &Value, at: String, entry: &str, out: &mut Vec<String>) {
    let Value::Object(m) = s else {
        return;
    };
    if m.get("$ref")
        .and_then(Value::as_str)
        .and_then(decode_fragment)
        .as_deref()
        == Some(entry)
    {
        out.push(at.clone());
    }
    for (k, v) in m {
        match (k.as_str(), v) {
            ("properties" | "$defs" | "definitions", Value::Object(p)) => {
                for (n, x) in p {
                    ref_pointers(x, format!("{at}/{k}/{}", escape(n)), entry, out);
                }
            }
            ("items", Value::Object(_)) => ref_pointers(v, format!("{at}/items"), entry, out),
            ("allOf" | "anyOf", Value::Array(a)) => {
                for (i, x) in a.iter().enumerate() {
                    ref_pointers(x, format!("{at}/{k}/{i}"), entry, out);
                }
            }
            _ => {}
        }
    }
}

/// The pointers of the nodes with `anyOf` in `s`, through the schema positions of S'.
fn any_of_pointers(s: &Value, at: String, out: &mut Vec<String>) {
    let Value::Object(m) = s else {
        return;
    };
    if m.get("anyOf").is_some_and(Value::is_array) {
        out.push(at.clone());
    }
    for (k, v) in m {
        match (k.as_str(), v) {
            ("properties" | "$defs" | "definitions", Value::Object(p)) => {
                for (n, x) in p {
                    any_of_pointers(x, format!("{at}/{k}/{}", escape(n)), out);
                }
            }
            ("items", Value::Object(_)) => any_of_pointers(v, format!("{at}/items"), out),
            ("allOf" | "anyOf", Value::Array(a)) => {
                for (i, x) in a.iter().enumerate() {
                    any_of_pointers(x, format!("{at}/{k}/{i}"), out);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::pipeline::t;
    use super::*;

    #[test]
    #[should_panic(expected = "differ on the valid sample")]
    fn harness_detects_a_dropped_branch() {
        let s = json!({"type":"object","properties":{"k":{"enum":["a"]}},"oneOf":[{"properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]});
        let mut sp = t(&s).schema;
        sp["anyOf"].as_array_mut().unwrap().pop();
        assert_equivalent(&s, &sp);
    }

    #[test]
    #[should_panic(expected = "but relax(S) rejects it")]
    fn harness_detects_a_required_intersection() {
        let s = json!({"allOf":[{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},{"properties":{"b":{"type":"string"}},"required":["b"]}]});
        let mut sp = t(&s).schema;
        sp["required"] = json!([]);
        assert_equivalent(&s, &sp);
    }

    #[test]
    fn harness_allows_the_extra_property_direction_only() {
        let s = json!({"type":"object","properties":{"a":{"type":"string"}}});
        let sp = t(&s).schema;
        assert_equivalent(&s, &sp);
        // The samples have the extra property, and S' rejects it while relax(S) accepts it.
        let extra = json!({"__extra__":1});
        assert!(samples(&s, SEED).iter().any(|x| x.value == extra));
        assert!(!jsonschema::is_valid(&sp, &extra) && jsonschema::is_valid(&relax(&s), &extra));
    }

    #[test]
    #[should_panic(expected = "differ on the valid sample")]
    fn harness_detects_a_branch_closed_too_early() {
        // The branch is closed before the parent property `id` is merged in: S' rejects every
        // value with `id`, also the values that differ from relax(S) only by difference 3.
        let s = json!({"type":"object","properties":{"id":{"type":"string"}},
            "oneOf":[{"properties":{"x":{"type":"string"}}}]});
        let mut sp = t(&s).schema;
        let b = sp["anyOf"][0]["properties"].as_object_mut().unwrap();
        assert!(b.remove("id").is_some(), "{sp}");
        assert_equivalent(&s, &sp);
    }

    #[test]
    #[should_panic(expected = "but S' rejects it")]
    fn harness_detects_a_loss_that_only_a_mutation_shows() {
        // Every valid sample is "a", which both accept. Only the `WrongTag` mutation "__wrong__"
        // shows that S' lost the other strings.
        let s = json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a"]});
        let mut sp = t(&s).schema;
        sp["properties"]["a"] = json!({"type":"string","enum":["a"]});
        assert_equivalent(&s, &sp);
    }

    #[test]
    fn harness_finds_a_witness_for_an_overlapping_branch() {
        // Branch 1 accepts only "a", and branch 0 accepts "a" too: the witness rule still finds
        // a witness for branch 1, so this must not panic.
        let s = json!({"type":"object","properties":{"a":{"type":"string"}}});
        let mut sp = t(&s).schema;
        sp["properties"]["a"] = json!({"anyOf":[{"type":"string"},{"type":"string","enum":["a"]}]});
        assert_equivalent(&s, &sp);
    }

    #[test]
    #[should_panic(expected = "no valid sample reaches branch 1")]
    fn harness_detects_an_unreachable_branch() {
        // `const` 7 is not among the samples, so no sample reaches branch 1.
        let s = json!({"type":"object","properties":{"a":{"type":"string"}}});
        let mut sp = t(&s).schema;
        sp["properties"]["a"] = json!({"anyOf":[{"type":"string"},{"type":"integer","const":7}]});
        assert_every_branch_is_reached(&sp, &[&json!({"a":"a"})]);
    }

    /// A kept `$defs` entry with `anyOf` and two use sites: one enum type in two fields.
    fn two_use_schema(second_branch: Value) -> Value {
        json!({"type":"object","additionalProperties":false,
            "properties":{"a":{"$ref":"#/$defs/E"},"b":{"items":{"$ref":"#/$defs/E"},"type":"array"}},
            "required":["a","b"],
            "$defs":{"E":{"anyOf":[{"type":"string"},second_branch]}}})
    }

    #[test]
    fn harness_reaches_the_branches_of_a_kept_entry_with_two_use_sites() {
        // No single sample puts the same branch at both use sites, but each branch has a witness
        // at one use site.
        let sp = two_use_schema(json!({"type":"integer"}));
        let (x, y) = (json!({"a":"s","b":[1]}), json!({"a":1,"b":["s"]}));
        assert_every_branch_is_reached(&sp, &[&x, &y]);
    }

    #[test]
    #[should_panic(expected = "no valid sample reaches branch 1 of the anyOf at '/$defs/E'")]
    fn harness_detects_an_unreachable_branch_of_a_kept_entry_with_two_use_sites() {
        let sp = two_use_schema(json!({"type":"integer","const":7}));
        let (x, y) = (json!({"a":"s","b":[1]}), json!({"a":"s","b":["s"]}));
        assert_every_branch_is_reached(&sp, &[&x, &y]);
    }

    /// Hand-written shapes for the rows of the merge table and the challenge items that the
    /// schemars corpus does not reach.
    #[test]
    fn hand_written_schemas_are_equivalent() {
        let o = |p: Value| json!({"type":"object","properties":{"p":p},"required":["p"]});
        let shapes = [
            // `number` and `integer` (challenge a); the `enum` intersection.
            o(json!({"allOf":[{"type":"number"},{"type":"integer"}]})),
            o(json!({"allOf":[{"type":["number","string"]},{"type":["integer","null"]}]})),
            o(json!({"allOf":[{"enum":["a","b","c"]},{"enum":["b","c","d"]}]})),
            o(json!({"allOf":[{"const":"b"},{"enum":["b","c"]}]})),
            // `required` is the union.
            json!({"allOf":[{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},
                {"properties":{"b":{"type":"string"}},"required":["b"]}]}),
            // A closed side removes the names that it does not allow.
            json!({"type":"object","properties":{"c":{"type":"string"},"a":{"type":"string"}},
                "allOf":[{"properties":{"a":{"type":"string"}},"additionalProperties":false}]}),
            // Two property schemas with `items` merge (challenge c); a merge with `anyOf` runs
            // again (challenge e).
            o(
                json!({"type":"array","allOf":[{"items":{"type":"object","properties":{"a":{"type":"string"}}}},
                {"items":{"properties":{"b":{"type":"integer"}}}}]}),
            ),
            json!({"type":"object","required":["p"],"allOf":[
                {"properties":{"p":{"type":"object","properties":{"a":{"type":"string"}}}}},
                {"properties":{"p":{"anyOf":[{"properties":{"k":{"const":1}},"required":["k"]},
                    {"properties":{"k":{"const":2},"z":{"type":"boolean"}},"required":["k"]}]}}}]}),
            // A ref composition (step 4) and a kept plain ref.
            json!({"type":"object","properties":{
                "v":{"$ref":"#/$defs/S","properties":{"t":{"const":"V"}},"required":["t"]},
                "w":{"$ref":"#/$defs/S"}},"$defs":{"S":{"type":"object","properties":{"s":{"type":"string"}},"required":["s"]}}}),
            // The open case-08 shape with `Option` (an `Any` branch is the identity).
            json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],
                "anyOf":[{"oneOf":[{"properties":{"type":{"const":"A"},"x":{"type":"string"}},"required":["type"]},
                {"properties":{"type":{"const":"B"},"y":{"type":"integer"}},"required":["type","y"]}]},{}]}),
            // `unevaluatedProperties: false` beside a flattened enum (challenge f).
            json!({"type":"object","properties":{"id":{"type":"string"}},"unevaluatedProperties":false,
                "oneOf":[{"properties":{"k":{"const":"A"},"x":{"type":"string"}},"required":["k"]},
                {"properties":{"k":{"const":"B"}},"required":["k"]}]}),
            // A required name that the type set cannot have removes `object` (challenge g).
            json!({"type":"object","properties":{"p":{"type":["object","null"],
                "properties":{"a":{"type":"string"}},"required":["b"]}}}),
            // `not: {}` is `false`; an optional `Never` property leaves `properties`.
            json!({"type":"object","properties":{"x":{"not":{}},"y":{"type":"string"}}}),
            // Removed limits (difference 1).
            o(
                json!({"type":"array","items":{"type":"integer","minimum":3},"minItems":2,"maxItems":4}),
            ),
        ];
        for s in shapes {
            assert_equivalent(&s, &t(&s).schema);
        }
    }

    #[test]
    fn relax_applies_differences_1_and_2_only() {
        let s = json!({"type":"object","minimum":1,"properties":{"not":{"type":"integer","maximum":3,"minItems":2},
            "o":{"oneOf":[{"const":1}],"anyOf":[{"const":1}]},"n":{"not":{"description":"d"}},
            "c":{"const":{"not":1,"oneOf":2}}},
            "$defs":{"D":{"oneOf":[{"type":"string","pattern":"a"}],"minItems":1}}});
        assert_eq!(
            relax(&s),
            json!({"type":"object","properties":{"not":{"type":"integer"},
                "o":{"anyOf":[{"const":1}],"allOf":[{"anyOf":[{"const":1}]}]},"n":false,
                "c":{"const":{"not":1,"oneOf":2}}},
                "$defs":{"D":{"anyOf":[{"type":"string","pattern":"a"}],"minItems":1}}})
        );
    }

    #[test]
    fn samples_reach_each_branch_and_each_optional_property() {
        let s = json!({"type":"object","properties":{"id":{"type":"string"},"o":{"type":"integer"}},
            "required":["id"],"oneOf":[{"properties":{"k":{"const":"A"},"x":{"type":"string"}},"required":["k"]},
            {"properties":{"k":{"const":"B"},"y":{"type":["string","null"]}},"required":["k"]}]});
        let v: Vec<Value> = samples(&s, SEED)
            .into_iter()
            .filter(|x| x.class == Class::Valid)
            .map(|x| x.value)
            .collect();
        for want in [
            json!({"id":"a","k":"A"}),
            json!({"id":"a","k":"A","x":"a","o":1}),
            json!({"id":"a","k":"B"}),
            json!({"id":"a","k":"B","y":null}),
            json!({"id":"a","k":"B","y":"a"}),
            json!({"id":"a","k":"A","o":1}),
        ] {
            assert!(v.contains(&want), "{want} not in {v:?}");
        }
        assert!(v.len() <= CAP);
    }

    #[test]
    fn samples_have_every_class_and_are_deterministic() {
        let s = json!({"type":"object","properties":{"k":{"const":"A"},"n":{"type":"integer"}},"required":["k"]});
        let a = samples(&s, SEED);
        let b = samples(&s, SEED);
        let text = |x: &[Sample]| {
            x.iter()
                .map(|y| format!("{:?}{}", y.class, y.value))
                .collect::<Vec<_>>()
        };
        assert_eq!(text(&a), text(&b));
        for class in [
            Class::Valid,
            Class::RequiredRemoved,
            Class::WrongTag,
            Class::WrongScalar,
            Class::Null,
            Class::ExtraProperty,
            Class::NonObject,
        ] {
            assert!(a.iter().any(|x| x.class == class), "{class:?}");
        }
        assert!(a.iter().any(|x| x.value == json!({"k":"__wrong__"})));
        assert!(a.iter().any(|x| x.value == json!({})));
    }
}
