# SMA-848 Closed-Schema Transform Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the "keep open" schema rewrite of the native output path with the closed-schema transform `T(S)` of Revision 2. The transform gives a schema inside the API subset that accepts the same values, or an early error before any HTTP request.

**Architecture:** The transform lives in one module directory, `translate/native_schema.rs` plus `translate/native_schema/*.rs`. The module works on an internal `Node` type and runs steps 0 to 9 of R2.4 in order. The Anthropic copy is built and tested first. Then it is copied to Bedrock byte for byte, except the `//!` lines. A script in the `fmt` job keeps the two copies in sync. Both providers call the transform only on the native path and map its error to `ModelError::Other`.

**Tech Stack:** Rust 1.94, `serde_json` (no `preserve_order`), `schemars` 1.2.3, `jsonschema` 0.64 (dev-dependency), `wiremock`, `tracing`.

**Spec:** `docs/superpowers/specs/2026-12-10-sma-848-anthropic-forced-tool-choice-design.md`, section "Revision 2 (2026-12-11): closed-schema transform" (R2.1 to R2.11). The earlier sections are history and context only.

## Global Constraints

- The two copies stay identical, except for lines that start with `//!`. This applies to every file of the module directory.
- No provider name appears in a `///` line or in code of the module. Provider text goes into `//!` lines only.
- `serde_json` has no `preserve_order`. Use `BTreeMap` and `BTreeSet` only. Do not iterate a `HashMap`.
- Runaway guard: error `size` at pointer `#` when the created-node counter goes above `100_000`.
- Error prefix (exact): `the output schema has no form that native structured output accepts:`
- Error type at the call sites: `ModelError::Other(anyhow::Error::new(e))`. No change to `paigasus-helikon-core`. No hand version bump of any crate.
- `UnsupportedSchema`, `NativeSchema` and every new item stay `pub(crate)` or narrower.
- The transform runs only on the native path. A handle on the `ForcedTool` path never runs it.
- The transform does not count or pre-check the API grammar limits (R2.5.1).
- R2.5 is a denylist. An unknown keyword passes through unchanged.
- `jsonschema` is a dev-dependency with `workspace = true`. `Cargo.lock` must get no new `[[package]]` entry.
- `rust_decimal` is not in `Cargo.lock`. Use the hand-written `Decimal` shape: `{"type": ["string", "number"], "pattern": ...}`.
- Pointers are RFC 6901 pointers into the input. The root is written `#`. Other pointers start with `/`, for example `/properties/a~1b`.
- Prose in docs, comments and commit messages is ASD-STE100: 20 words for an instruction, 25 for a description, active voice.
- Commit format: `<type>(<scope>): SMA-848 <lowercase subject>`. Scopes come from `.versionrc`: `providers`, `spec`, `plan`, `readme`, `docs`, `workflows`, `contributing`, `claude`.
- Every commit ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Stage explicit paths only. Never `git add -A` or `git add .`: `.env` and `.claude` are not ignored.
- Never run a git command that moves `HEAD` or a branch. `git restore --source=HEAD -- <path>` is allowed.
- Work in the foreground. Do not end a step before its command reaches a terminal status.
- Run every command from the worktree root: `cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-848 || exit 1`.

## Review Focus

1. A handle on the forced path with a `HashMap` or recursive output type must still send the forced request, as on `main`. Tests: Task 11 `forced_handle_with_map_schema_sends_the_forced_request`, Task 12 `native_map_schema_fails_and_forced_map_schema_builds`.
2. A `$defs` entry that one property uses as a plain `$ref` and an `allOf` uses in a merge must appear one time in `$defs` and one time inlined. Test: Task 6 `def_used_plain_and_merged_is_kept_once_and_inlined_once`.
3. Property and definition names with `/`, `~` or a space must appear escaped in error pointers and in removed-branch pointers. Test: Task 3 `error_pointer_escapes_names`.
4. A large legitimate schema (about 10 000 nodes, no product) must pass the runaway guard. Test: Task 7 `ten_thousand_node_schema_passes_the_guard`.
5. A `deny_unknown_fields` parent with a flattened `Option<Enum>` must give closed branches and a closed `None` branch that accepts the serialized `None`. Test: Task 10 corpus type `DenyOptionFlatten`.

---

## File Structure

Anthropic crate root: `crates/paigasus-helikon-providers-anthropic/`. Bedrock crate root: `crates/paigasus-helikon-providers-bedrock/`. The module files below exist in both crates under `src/translate/`.

| File | Responsibility |
| --- | --- |
| `native_schema.rs` | Module doc (provider text in `//!`), `mod` declarations, `native_output_schema`, re-exports. Old rule code is removed in Task 11. |
| `native_schema/error.rs` | `UnsupportedSchema`, `ERROR_PREFIX`, the remedy constants, `Budget`. |
| `native_schema/input.rs` | Step 0: `check_input`. |
| `native_schema/node.rs` | `Node`, `Mark`, `Source`, `Ref`, `TypeSet`, step 1 `parse`, `to_value`. |
| `native_schema/refs.rs` | Step 2: `Defs` (expansion cache) and `finish` (keep or inline). |
| `native_schema/merge.rs` | Step 3: `merge` (the `M` table) and `merge_all_of`. |
| `native_schema/distribute.rs` | Step 5 and the fixpoint driver `normalize`. |
| `native_schema/close.rs` | Steps 6, 7 and 8: `close`. |
| `native_schema/check.rs` | Step 9: `check_subset`. |
| `native_schema/pipeline.rs` | `NativeSchema`, `Report`, `transform`, test helper `upto`. |
| `native_schema/equiv.rs` | `#[cfg(test)]` equivalence harness. |
| `native_schema/corpus.rs` | `#[cfg(test)]` schemars corpus. |
| Anthropic `src/translate/probe_evidence.rs` | `#[cfg(test)]` check of the committed probe values. Anthropic only. |
| `scripts/check-native-schema-sync.sh` | Copy-sync check, run by the `fmt` job. |
| `docs/superpowers/probes/2026-12-11-sma-848-closed-schema/` | Probe cases, runners, response bodies and results. |

Shared internal types (defined in Tasks 3 and 4, used by all later tasks):

```rust
// error.rs
pub(crate) const ERROR_PREFIX: &str =
    "the output schema has no form that native structured output accepts:";
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnsupportedSchema {
    pub(crate) keyword: &'static str,
    pub(crate) pointer: String,
    pub(crate) remedy: &'static str,
}
pub(super) const MAX_CREATED_NODES: usize = 100_000;
pub(super) struct Budget { created: usize }
impl Budget {
    pub(super) fn new() -> Self;
    pub(super) fn add(&mut self, n: usize) -> Result<(), UnsupportedSchema>; // Err when created > MAX
}

// node.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mark { Schema, Any, Never }
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum JsonType { Array, Boolean, Integer, Null, Number, Object, String }
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TypeSet(pub(super) BTreeSet<JsonType>);
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Ref { pub(super) raw: String, pub(super) target: String } // target: decoded pointer, e.g. "/$defs/Money"
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Source { pub(super) keyword: &'static str, pub(super) branches: Vec<Node> } // "anyOf" | "oneOf"
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Node {
    pub(super) mark: Mark,
    pub(super) origin: String,                         // input pointer
    pub(super) types: Option<TypeSet>,                 // None = every type
    pub(super) properties: Option<BTreeMap<String, Node>>,
    pub(super) required: Option<BTreeSet<String>>,
    pub(super) closed: bool,                           // additionalProperties: false
    pub(super) unevaluated_closed: bool,
    pub(super) forbidden: BTreeSet<String>,            // names that a merge removed
    pub(super) items: Option<Box<Node>>,
    pub(super) all_of: Vec<Node>,
    pub(super) any_of: Vec<Source>,
    pub(super) reference: Option<Ref>,                 // Some only on a plain-ref node
    pub(super) keywords: BTreeMap<String, Value>,      // const, enum, pattern, format, limits, annotations, unknown
}

// pipeline.rs
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NativeSchema {
    pub(crate) schema: Value,
    pub(crate) removed_branches: Vec<String>,
    pub(crate) closed_free_objects: Vec<String>,
}
#[derive(Debug, Default)]
pub(super) struct Report { pub(super) removed_branches: Vec<String>, pub(super) closed_free_objects: Vec<String> }
pub(crate) fn transform(schema: &Value) -> Result<NativeSchema, UnsupportedSchema>;
#[cfg(test)]
pub(super) fn upto(schema: &Value, last_step: u8) -> Result<(Value, Report), UnsupportedSchema>; // last_step: 1, 2, 5, 8
```

Definitions that every task uses:

- **Object keyword:** `properties`, `required`, `additionalProperties`, or a type set that contains `object`.
- **Value keyword:** any keyword except the annotations `title`, `description`, `default`, `examples`, `deprecated`, `readOnly`, `writeOnly`, `$comment`. The `unevaluated_closed` flag counts as a value keyword.
- **Leaf node:** a node with no `properties`, `required`, `closed`, `unevaluated_closed`, `items`, `any_of`, `reference`, and a type set without `object` and `array`.
- **Type order in output:** one type is a string. More than one type is an array in alphabetical order, for example `["number", "string"]`.

---

### Task 1: Owner-run probes and spec update

This task needs the owner (Sven). The builder prepares the commands and folds in the results.

**Files:**
- Read: `/private/tmp/claude-501/s/346765621236/scratchpad/apiprobe/` (probe folder)
- Modify: `docs/superpowers/specs/2026-12-10-sma-848-anthropic-forced-tool-choice-design.md` (R2.1, R2.5.1)

**Interfaces:**
- Consumes: none.
- Produces: `run-anthropic-cases4.log`, `out-anthropic-cases4/001.json` to `003.json`, `run-bedrock.log`, `out-bedrock/001` to `044` (`.json` or `.err`) in the probe folder.

- [ ] **Step 1: Ask Sven to run the direct API probe for cases 56 to 58**

```bash
cd /private/tmp/claude-501/s/346765621236/scratchpad/apiprobe || exit 1
CASES=cases4.jsonl OUT=out-anthropic-cases4 ./probe.sh | tee run-anthropic-cases4.log
```

Expected: three lines that start with `56`, `57` and `58`. `OUT=out-anthropic-cases4` is necessary. The default `out-anthropic` would overwrite the bodies `001.json` to `003.json` of cases 15 to 17.

- [ ] **Step 2: Ask Sven to run the Bedrock probe for cases 15 to 58**

```bash
cd /private/tmp/claude-501/s/346765621236/scratchpad/apiprobe || exit 1
cat cases2.jsonl cases3.jsonl cases4.jsonl > cases234.jsonl
eval "$(aws configure export-credentials --profile maip-dev-admin --format env)"
CASES=cases234.jsonl OUT=out-bedrock ./probe-bedrock.sh | tee run-bedrock.log
```

Expected: 44 lines, `15 ...` to `58 ...`. Each line has `OK` or `ERROR`. The Bedrock runner records no request ID (see the spec ruling in the final report).

- [ ] **Step 3: Compare the Bedrock results with the direct API results**

Read `run-bedrock.log` and the table of R2.1. Apply this decision table:

| Difference | Action |
| --- | --- |
| None | Continue. |
| Only the error text of a limit case (25, 26, 47, 48, 49, 53, 54, 55) | Record the Bedrock text. No code change. The READMEs quote both texts. |
| A case that the transform relies on as proof (15 to 21, 24, 27 to 34, 36 to 46, 50 to 52) gives an error on Bedrock | Stop. Report the case and the error to Sven. Do not start Task 3. A provider-specific rule needs a spec revision, because the copies must stay identical. |
| Case 22, 23 or 35 gives 200 on Bedrock | Record it. Keep the keyword in the error list, because the direct API rejects it. |
| Case 56, 57 or 58 differs between the providers | Record both results. The README of each crate states its own result. No code change, because the transform does not pre-check limits. |

- [ ] **Step 4: Fold the results into the spec**

Add to R2.1 a table "Results of cases 56 to 58" (direct API) and a table "Bedrock results of cases 15 to 58". Use the same columns as the existing table. Under R2.5.1, replace "Probe case 56 tests ..." and "Probe cases 57 and 58 test ..." with the measured result in one sentence each.

- [ ] **Step 5: Commit**

`.markdownlint-cli2.jsonc` ignores `docs/superpowers/**`, so no lint gate applies to this file. Keep the table format of R2.1.

```bash
git add docs/superpowers/specs/2026-12-10-sma-848-anthropic-forced-tool-choice-design.md
git commit -m "docs(spec): SMA-848 add the bedrock probe results and cases 56 to 58

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 2: Commit the probe artifacts

The scratchpad can be cleared by a reboot. Commit the evidence before the code work starts.

**Files:**
- Create: `docs/superpowers/probes/2026-12-11-sma-848-closed-schema/` with `README.md`, `probe.sh`, `probe-bedrock.sh`, `cases.jsonl`, `cases2.jsonl`, `cases3.jsonl`, `cases4.jsonl`, `out-anthropic/`, `out-anthropic-cases4/`, `out-bedrock/`, `run-anthropic-cases4.log`, `run-bedrock.log`

**Interfaces:**
- Consumes: Task 1 outputs.
- Produces: the folder that Task 10 `probe_values_match_s_and_s_prime` reads.

- [ ] **Step 1: Copy the files**

Copy the files above from the probe folder. Do not copy `cases23.jsonl` or `cases234.jsonl`. They are concatenations.

- [ ] **Step 2: Write `README.md`**

Use the content of `results.md` (cases 01 to 14) and the tables of R2.1 for cases 15 to 58. Add a section "Files" with this mapping:

- `out-anthropic/NNN.json`: case `14 + NNN`, from `cases2.jsonl` then `cases3.jsonl` (001 is case 15, 041 is case 55).
- `out-anthropic-cases4/NNN.json`: case `55 + NNN`.
- `out-bedrock/NNN.json` or `.err`: case `14 + NNN` (001 is case 15, 044 is case 58).
- Cases 01 to 14 have no recorded body.

State that `probe-bedrock.sh` uses `converse`, not `ConverseStream`, and records no request ID. The reason: the AWS CLI shows the ID only with `--debug`, and `--debug` writes the session token.

- [ ] **Step 3: Scan for secrets**

```bash
grep -rEl 'sk-ant-|AKIA[0-9A-Z]{16}|ASIA[0-9A-Z]{16}|X-Amz-Security-Token|aws_secret_access_key' docs/superpowers/probes/2026-12-11-sma-848-closed-schema
```

Expected: no output, exit status 1.

- [ ] **Step 4: Check the format**

`.markdownlint-cli2.jsonc` ignores `docs/superpowers/**`. Use the heading and table style of the spec so that the file stays readable.

- [ ] **Step 5: Commit**

```bash
git add docs/superpowers/probes/2026-12-11-sma-848-closed-schema
git status --short docs/superpowers/probes
git commit -m "docs(spec): SMA-848 add the closed-schema probe cases and results

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

Expected from `git status --short`: only `A` lines under the new folder.

### Task 3: Module skeleton, error type, runaway guard and step 0

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs` (add `mod` declarations only)
- Create: `crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/{error.rs,input.rs,pipeline.rs}`

**Interfaces:**
- Consumes: none.
- Produces: `UnsupportedSchema`, `ERROR_PREFIX`, `Budget`, `MAX_CREATED_NODES` (see File Structure); `pub(super) fn check_input(root: &Value) -> Result<(), UnsupportedSchema>`; `pub(super) fn decode_fragment(raw: &str) -> Option<String>` (moved from the old `ref_target` and `percent_decode`); `pub(super) fn escape(name: &str) -> String` (RFC 6901: `~` to `~0`, `/` to `~1`); `transform` that runs step 0 only and then returns the input unchanged in `NativeSchema`.

Declare the new modules in `native_schema.rs` with `#[cfg_attr(not(test), allow(dead_code))]` on each `mod` line. Task 11 removes these attributes.

Remedy constants in `error.rs` (exact text):

| Constant | Text | Keywords |
| --- | --- | --- |
| `REMEDY_MAP` | ``Use `Vec<Entry>` with a key field.`` | `additionalProperties`, `patternProperties` |
| `REMEDY_PROPERTY_NAMES` | ``Use `Vec<Entry>`.`` | `propertyNames` |
| `REMEDY_STRUCT` | `Use a struct.` | `unevaluatedProperties` |
| `REMEDY_SCALAR_TAG` | `Use a scalar tag.` | `const`, `enum` |
| `REMEDY_RECURSION` | `Use a non-recursive type.` | `$ref` |
| `REMEDY_SIZE` | `Make the output type smaller.` | `size` |
| `REMEDY_TUPLE` | ``Use a struct or `Vec<T>`.`` | `prefixItems`, `items`, `additionalItems`, `unevaluatedItems` |
| `REMEDY_CONSTRAINT` | `Remove the constraint.` | `contains`, `minContains`, `maxContains`, `dependentRequired`, `dependentSchemas`, `dependencies`, `minProperties`, `maxProperties` |
| `REMEDY_CONDITION` | `Remove the condition.` | `then`, `else` |
| `REMEDY_ANY` | ``Use a typed field in place of `serde_json::Value`.`` | `schema` (Any) |
| `REMEDY_NEVER` | `Remove the field.` | `schema` (Never) |
| `REMEDY_REQUIRED` | `Declare the property.` | `required` |
| `REMEDY_COMPOSITION` | `Simplify the composition.` | `allOf`, `anyOf` |
| `REMEDY_INTERNAL` | `Report a bug.` | `internal` |

`Display`: `` format!("{ERROR_PREFIX} `{keyword}` at {pointer}. {remedy}") ``. Implement `std::error::Error`.

Step 0 rules (R2.4 step 0, R2.5). Walk from the root through the subschema positions only: values of `properties`, `items` as a schema, members of `allOf`, `anyOf`, `oneOf`, and `$ref` targets. Keep a stack of expanded targets with `#` on it. A ref to a target on the stack is recursive. Look into `then` and `else` only to find an object keyword. Detect draft 07 or older from a root `$schema` that contains `draft-04`, `draft-06` or `draft-07`; then ignore the keywords beside `$ref`.

- [ ] **Step 1: Write the failing tests in `input.rs` and `error.rs`**

```rust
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
    assert_eq!(err(json!({"type":"object","additionalProperties":true})), ("additionalProperties", "#".into()));
}
#[test]
fn step0_forbidden_keywords_give_their_keyword() {
    for (kw, val) in [
        ("patternProperties", json!({"^a":{}})), ("propertyNames", json!({"pattern":"^a"})),
        ("prefixItems", json!([{}])), ("additionalItems", json!({})), ("unevaluatedItems", json!(false)),
        ("contains", json!({})), ("minContains", json!(1)), ("maxContains", json!(2)),
        ("dependentRequired", json!({"a":["b"]})), ("dependentSchemas", json!({"a":{}})),
        ("dependencies", json!({"a":["b"]})), ("minProperties", json!(1)), ("maxProperties", json!(2)),
        ("items", json!([{"type":"string"}])),
        ("unevaluatedProperties", json!({"type":"string"})),
    ] {
        let s = json!({"type":"object","properties":{"p":{kw: val}}});
        assert_eq!(err(s), (kw, "/properties/p".into()), "{kw}");
    }
}
#[test]
fn step0_unevaluated_properties_false_is_accepted() {
    assert!(check_input(&json!({"type":"object","unevaluatedProperties":false})).is_ok());
}
#[test]
fn step0_complex_const_and_enum() {
    assert_eq!(err(json!({"properties":{"c":{"const":{"a":1}}}})), ("const", "/properties/c".into()));
    assert_eq!(err(json!({"enum":[[1]]})), ("enum", "#".into()));
    assert!(check_input(&json!({"enum":["a",null,1],"properties":{"k":{"const":"x"}}})).is_ok());
}
#[test]
fn step0_then_else_with_object_keyword() {
    assert_eq!(err(json!({"if":{"type":"string"},"then":{"properties":{"a":{}}}})), ("then", "#".into()));
    assert_eq!(err(json!({"if":{"type":"string"},"else":{"required":["a"]}})), ("else", "#".into()));
    assert!(check_input(&json!({"if":{"type":"string"},"then":{"minLength":1}})).is_ok());
}
#[test]
fn step0_identity_keywords_give_ref() {
    assert_eq!(err(json!({"properties":{"a":{"$id":"x","type":"string"}}})), ("$ref", "/properties/a".into()));
    for kw in ["$anchor", "$dynamicRef", "$recursiveRef"] {
        assert_eq!(err(json!({"properties":{"a":{kw:"x"}}})), ("$ref", "/properties/a".into()), "{kw}");
    }
    assert!(check_input(&json!({"$id":"urn:root","type":"string"})).is_ok());
}
#[test]
fn step0_non_local_and_dangling_refs() {
    assert_eq!(err(json!({"$ref":"https://x.test/s.json"})), ("$ref", "#".into()));
    assert_eq!(err(json!({"properties":{"a":{"$ref":"#/$defs/Missing"}}})), ("$ref", "/properties/a".into()));
}
#[test]
fn step0_ref_to_root_is_recursive() {
    assert_eq!(err(json!({"type":"object","properties":{"n":{"$ref":"#"}}})), ("$ref", "/properties/n".into()));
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
    let s = json!({"type":"object","$defs":{"Bad":{"additionalProperties":{"type":"integer"}}}});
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
fn error_pointer_escapes_names() { // Review Focus 3
    assert_eq!(err(json!({"properties":{"a/b~c":{"patternProperties":{}}}})), ("patternProperties", "/properties/a~1b~0c".into()));
    let s = json!({"type":"object","properties":{"x":{"$ref":"#/$defs/My%20Type"}},"$defs":{"My Type":{"propertyNames":{}}}});
    assert_eq!(err(s), ("propertyNames", "/$defs/My Type".into()));
}
// error.rs
#[test]
fn display_starts_with_the_fixed_prefix() {
    let e = UnsupportedSchema { keyword: "additionalProperties", pointer: "/properties/m".into(), remedy: REMEDY_MAP };
    assert_eq!(e.to_string(), "the output schema has no form that native structured output accepts: `additionalProperties` at /properties/m. Use `Vec<Entry>` with a key field.");
}
#[test]
fn budget_errors_above_100_000() {
    let mut b = Budget::new();
    assert!(b.add(100_000).is_ok());
    let e = b.add(1).unwrap_err();
    assert_eq!((e.keyword, e.pointer.as_str()), ("size", "#"));
}
```

- [ ] **Step 2: Run the tests to verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::`
Expected: compile error, for example `cannot find function check_input`.

- [ ] **Step 3: Implement `error.rs`, `input.rs` and `pipeline.rs`**

Signatures are in Interfaces. `transform` calls `check_input` and returns `NativeSchema { schema: input.clone(), removed_branches: vec![], closed_free_objects: vec![] }` for now.

- [ ] **Step 4: Run the tests to verify that they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::`
Expected: `test result: ok.` The 76 old tests also pass.

- [ ] **Step 5: Run the gates**

```bash
cargo fmt --all -- --check
cargo clippy -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --all-features
```

Expected: no output from `fmt`; `clippy` ends with `Finished`; every `test result:` line says `ok`.

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/error.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/input.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/pipeline.rs
git commit -m "fix(providers): SMA-848 add the closed-schema error type and the input check

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 4: Node model, step 1 and serialization

**Files:**
- Create: `crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/node.rs`
- Modify: `.../native_schema/pipeline.rs` (`upto(s, 1)`), `.../native_schema.rs` (`mod node`)

**Interfaces:**
- Consumes: Task 3 (`decode_fragment`, `escape`).
- Produces: the `Node` types of File Structure;
  `pub(super) fn parse(root: &Value, v: &Value, origin: &str, draft07: bool) -> Node`;
  `pub(super) fn to_value(n: &Node) -> Value`;
  `impl TypeSet { pub(super) fn parse(v: &Value) -> Option<TypeSet>; pub(super) fn intersect(&self, o: &TypeSet) -> TypeSet; pub(super) fn contains(&self, t: JsonType) -> bool; pub(super) fn is_empty(&self) -> bool }`;
  `impl Node { pub(super) fn count(&self) -> usize; pub(super) fn is_leaf(&self) -> bool; pub(super) fn has_value_keywords(&self) -> bool; pub(super) fn any(origin: &str) -> Node; pub(super) fn never(origin: &str) -> Node }`;
  `pub(super) const REMOVED_KEYWORDS: [&str; 11]` (moved, same 11 names); `pub(super) const ANNOTATIONS: [&str; 8]`.

Step 1 rules, in this order:

1. `{"not": {}}` (also with annotations), `false` and `{"enum": []}` give `Mark::Never`.
2. Remove `REMOVED_KEYWORDS`, `minItems` greater than 1, `$schema`, `$comment`, and the root `$id`.
3. `oneOf` and `anyOf` each become one `Source`, with `keyword` `"anyOf"` or `"oneOf"`. The `anyOf` source comes first (sorted key order).
4. A `$ref` with other keywords (draft 2019-09 or later) becomes an `all_of` member that is a plain-ref node. The own keywords stay on the node. A plain `$ref` gives a node with only `reference`.
5. `unevaluatedProperties: false` sets `unevaluated_closed`. `additionalProperties: false` sets `closed`.
6. A node with only annotations after rules 1 to 5 gives `Mark::Any`. `true` and `{}` give `Mark::Any`.
7. `$defs` and `definitions` are not parsed into the node. `refs.rs` reads them from the input root.

`to_value` writes `anyOf` for every source. It writes `type` in the type order of File Structure. It writes `Never` as `false`, and `Any` as its annotations (`{}` when it has none).

`TypeSet::intersect`: keep a type that both sides contain. Also keep `integer` when one side has `number` and the other has `integer`.

- [ ] **Step 1: Write the failing tests in `node.rs`**

```rust
fn p(v: Value) -> Node { parse(&v, &v, "#", false) }

#[test]
fn step1_never_forms() {
    for v in [json!({"not":{},"description":"x"}), json!(false), json!({"enum":[]})] {
        assert_eq!(p(v.clone()).mark, Mark::Never, "{v}");
    }
}
#[test]
fn step1_any_forms() {
    for v in [json!(true), json!({}), json!({"description":"d"}), json!({"default":null}),
              json!({"title":"t","examples":[1],"deprecated":true,"readOnly":true,"writeOnly":false})] {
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
    assert_eq!(to_value(&p(json!({"type":"array","items":{"type":"string"},"minItems":2,"maxItems":3,"uniqueItems":true}))),
               json!({"type":"array","items":{"type":"string"}}));
    assert_eq!(to_value(&p(json!({"type":"array","items":{"type":"string"},"minItems":1}))),
               json!({"type":"array","items":{"type":"string"},"minItems":1}));
}
#[test]
fn step1_not_with_content_is_removed() {
    assert_eq!(to_value(&p(json!({"type":"integer","format":"int32","not":{"const":0}}))), json!({"type":"integer","format":"int32"}));
}
#[test]
fn step1_one_of_beside_any_of_gives_two_sources() {
    let n = p(json!({"anyOf":[{"type":"string"}],"oneOf":[{"type":"null"}]}));
    assert_eq!(n.any_of.iter().map(|s| s.keyword).collect::<Vec<_>>(), ["anyOf", "oneOf"]);
    assert_eq!(n.any_of[1].branches[0].origin, "/oneOf/0");
}
#[test]
fn step1_ref_with_siblings_becomes_all_of_member() {
    let n = p(json!({"$ref":"#/$defs/A","description":"field"}));
    assert_eq!(n.all_of.len(), 1);
    assert_eq!(n.all_of[0].reference.as_ref().unwrap().target, "/$defs/A");
    assert_eq!(n.keywords["description"], json!("field"));
}
#[test]
fn step1_draft07_ignores_keywords_beside_ref() {
    let root = json!({"$schema":"http://json-schema.org/draft-07/schema#"});
    let n = parse(&root, &json!({"$ref":"#/definitions/A","type":"string"}), "/properties/a", true);
    assert!(n.reference.is_some() && n.keywords.is_empty() && n.types.is_none() && n.all_of.is_empty());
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
    assert_eq!(t(json!("number")).intersect(&t(json!("integer"))), t(json!("integer")));
    assert_eq!(t(json!(["number","string"])).intersect(&t(json!(["integer","null"]))), t(json!("integer")));
    assert!(t(json!("string")).intersect(&t(json!("integer"))).is_empty());
}
#[test]
fn decimal_type_array_is_written_in_alphabetical_order() { // R2.1 case 43
    let v = json!({"type":["string","number"],"pattern":"^-?[0-9]+(\\.[0-9]+)?$"});
    assert_eq!(to_value(&p(v)), json!({"type":["number","string"],"pattern":"^-?[0-9]+(\\.[0-9]+)?$"}));
}
```

- [ ] **Step 2: Run the tests to verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::node`
Expected: compile error, `cannot find function parse`.

- [ ] **Step 3: Implement `node.rs` and extend `upto` with `last_step == 1` (`check_input`, `parse`, `to_value`)**

- [ ] **Step 4: Run the tests to verify that they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::`
Expected: `test result: ok.`

- [ ] **Step 5: Run the gates of Task 3 Step 5**

Expected: the same output as in Task 3.

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/node.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/pipeline.rs
git commit -m "fix(providers): SMA-848 add the schema node model and keyword normalization

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 5: Step 2, keep or inline each `$ref`

**Files:**
- Create: `crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/refs.rs`
- Modify: `.../native_schema/pipeline.rs` (`upto(s, 2)`), `.../native_schema.rs` (`mod refs`)

**Interfaces:**
- Consumes: Task 4 (`parse`, `Node`, `Ref`), Task 3 (`Budget`).
- Produces:
  `pub(super) struct Defs<'a>` with `pub(super) fn new(root: &'a Value, draft07: bool) -> Self`;
  `pub(super) fn expand(&mut self, r: &Ref, budget: &mut Budget) -> Result<Node, UnsupportedSchema>` (returns a clone of the cached pre-close form; counts the clone with `Node::count`);
  `pub(super) fn finish(root: Node, defs: &mut Defs<'_>, budget: &mut Budget) -> Result<(Node, Kept), UnsupportedSchema>`;
  `pub(super) struct Kept { pub(super) keyword: &'static str, pub(super) entries: BTreeMap<String, Node> }` (`"$defs"` or `"definitions"`; entries keyed by decoded name, each in pre-close form);
  `#[cfg(test)] pub(super) fn expansions(&self) -> usize`.

Rules (R2.4 step 2, with the ruling of this plan):

- The cache holds the **pre-close form** of each target: the result of steps 1 to 5 (parse, then `normalize` from Task 7 when it exists). Steps 6 to 8 never run on a cached form. The reason: closing a target before a merge would forbid the properties of the other side.
- A ref whose cached form is `Any` or `Never` is replaced by that mark. It is never kept.
- `finish` runs after `normalize`. Every ref that a merge reaches is already inlined by `merge` (Task 6). `finish` decides the refs that are left:
  - The root is an object root when its mark is `Schema`, it has no `any_of`, and its type set is `{object}`, or it has no `type` and has an object keyword.
  - Object root: keep a ref to a whole root entry (`/$defs/<name>` or `/definitions/<name>`). Inline a ref to a deeper pointer. A kept entry is finished in the same way (transitively).
  - Any other root: inline every ref, and return an empty `Kept`.
- A kept ref keeps its input `raw` string.
- Root `$defs` or `definitions` in the output hold only the kept entries. No other node has `$defs` or `definitions`.

- [ ] **Step 1: Write the failing tests in `refs.rs`**

```rust
fn out(s: Value) -> Value { upto(&s, 2).unwrap().0 }
fn money() -> Value { json!({"type":"object","properties":{"x":{"type":"string"}}}) }

#[test]
fn plain_ref_in_property_items_and_branch_is_kept() {
    let s = json!({"type":"object","properties":{
        "a":{"$ref":"#/$defs/M"},
        "b":{"type":"array","items":{"$ref":"#/$defs/M"}},
        "c":{"anyOf":[{"$ref":"#/$defs/M"},{"type":"null"}]}},"$defs":{"M":money()}});
    let v = out(s.clone());
    assert_eq!(v["properties"]["a"], json!({"$ref":"#/$defs/M"}));
    assert_eq!(v["properties"]["b"]["items"], json!({"$ref":"#/$defs/M"}));
    assert_eq!(v["properties"]["c"]["anyOf"][0], json!({"$ref":"#/$defs/M"}));
    assert_eq!(v["$defs"].as_object().unwrap().keys().collect::<Vec<_>>(), ["M"]);
    let root = &s; let mut d = Defs::new(root, false); let mut b = Budget::new();
    let _ = finish(parse(root, root, "#", false), &mut d, &mut b).unwrap();
    assert_eq!(d.expansions(), 1);
}
#[test]
fn nested_pointer_ref_is_inlined() {
    let v = out(json!({"type":"object","properties":{"a":{"$ref":"#/$defs/M/properties/x"}},"$defs":{"M":money()}}));
    assert_eq!(v["properties"]["a"], json!({"type":"string"}));
    assert!(v.get("$defs").is_none());
}
#[test]
fn non_object_root_inlines_every_ref_and_drops_defs() {
    let v = out(json!({"anyOf":[{"$ref":"#/$defs/M"},{"type":"null"}],"$defs":{"M":money()}}));
    assert_eq!(v["anyOf"][0], money());
    assert!(v.get("$defs").is_none());
}
#[test]
fn kept_entries_are_transitive_and_unreferenced_entries_are_removed() {
    let v = out(json!({"type":"object","properties":{"a":{"$ref":"#/$defs/M"}},"$defs":{
        "M":{"type":"object","properties":{"n":{"$ref":"#/$defs/N"}}},
        "N":{"type":"string"},"O":{"type":"integer"}}}));
    assert_eq!(v["$defs"].as_object().unwrap().keys().collect::<Vec<_>>(), ["M", "N"]);
}
#[test]
fn non_root_defs_are_removed() {
    let v = out(json!({"type":"object","properties":{"a":{"type":"object","$defs":{"X":{"type":"string"}},"properties":{}}}}));
    assert!(v["properties"]["a"].get("$defs").is_none());
}
#[test]
fn percent_encoded_and_tilde_names_are_kept_with_the_raw_ref() {
    let v = out(json!({"type":"object","properties":{"a":{"$ref":"#/$defs/a~1b"},"b":{"$ref":"#/$defs/My%20Type"}},
        "$defs":{"a/b":{"type":"string"},"My Type":{"type":"integer"}}}));
    assert_eq!(v["properties"]["a"], json!({"$ref":"#/$defs/a~1b"}));
    assert_eq!(v["properties"]["b"], json!({"$ref":"#/$defs/My%20Type"}));
    assert_eq!(v["$defs"]["a/b"], json!({"type":"string"}));
    assert_eq!(v["$defs"]["My Type"], json!({"type":"integer"}));
}
#[test]
fn definitions_keyword_stays_definitions() {
    let v = out(json!({"type":"object","properties":{"a":{"$ref":"#/definitions/M"}},"definitions":{"M":money()}}));
    assert_eq!(v["definitions"]["M"], money());
}
#[test]
fn draft07_ref_with_siblings_is_kept_as_plain_ref() {
    let v = out(json!({"$schema":"http://json-schema.org/draft-07/schema#","type":"object",
        "properties":{"a":{"$ref":"#/definitions/M","description":"ignored"}},"definitions":{"M":money()}}));
    assert_eq!(v["properties"]["a"], json!({"$ref":"#/definitions/M"}));
}
#[test]
fn ref_to_any_entry_becomes_any() {
    let s = json!({"type":"object","properties":{"a":{"$ref":"#/$defs/V"}},"$defs":{"V":{"description":"value"}}});
    let mut d = Defs::new(&s, false); let mut b = Budget::new();
    let r = Ref { raw: "#/$defs/V".into(), target: "/$defs/V".into() };
    assert_eq!(d.expand(&r, &mut b).unwrap().mark, Mark::Any);
}
```

- [ ] **Step 2: Run the tests to verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::refs`
Expected: compile error, `cannot find type Defs`.

- [ ] **Step 3: Implement `refs.rs`; extend `upto` with `last_step == 2` (`parse`, `finish`, `to_value` with the kept entries under the root)**

- [ ] **Step 4: Run the tests to verify that they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::`
Expected: `test result: ok.`

- [ ] **Step 5: Run the gates of Task 3 Step 5**

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/refs.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/pipeline.rs
git commit -m "fix(providers): SMA-848 keep plain root refs and inline the other refs

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 6: Step 3, the merge `M`

**Files:**
- Create: `crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/merge.rs`
- Modify: `.../native_schema.rs` (`mod merge`)

**Interfaces:**
- Consumes: Task 4 (`Node`, `TypeSet`), Task 5 (`Defs::expand`), Task 3 (`Budget`).
- Produces:
  `pub(super) fn merge(a: Node, b: Node, start: &str, defs: &mut Defs<'_>, budget: &mut Budget) -> Result<Node, UnsupportedSchema>`;
  `pub(super) fn merge_all_of(n: Node, defs: &mut Defs<'_>, budget: &mut Budget) -> Result<Node, UnsupportedSchema>` (folds the own keywords, then each member in order; `start` is `n.origin`).

Rules: the `M` table of R2.4 step 3, with these decisions:

- A side with `reference` is expanded with `Defs::expand` before the merge (refs that a merge reaches are inlined).
- `M(Any, x)` is `x` with the annotations merged. `M(Never, x)` is `Never`.
- `properties`: after the union, remove each name that a closed side does not declare. Add each removed name to `forbidden`. Task 8 reads `forbidden`.
- `required`: union. `closed`: true when one side is closed. `unevaluated_closed`: true when one side has it.
- Annotations: the value of the left side wins (the left side is the node itself or the fold so far).
- `pattern`, `format` or another keyword with different values: when the merged type set has no `string`, remove `pattern` and `format`. Else, on a leaf, move the keyword into `all_of` members `{kw: a}` and `{kw: b}` in fold order. Else give the error `allOf` at `start`.
- Each node that `merge` creates adds 1 to the budget.

- [ ] **Step 1: Write the failing tests in `merge.rs`**

Test helper: `fn m(s: Value) -> Result<Value, (&'static str, String)>` parses `s`, runs `merge_all_of` on the root, and returns `to_value` or the error keyword and pointer.

```rust
#[test] fn merge_type_number_and_integer_gives_integer() { // challenge (a)
    assert_eq!(m(json!({"allOf":[{"type":"number"},{"type":"integer"}]})).unwrap(), json!({"type":"integer"})); }
#[test] fn merge_disjoint_types_give_never() {
    assert_eq!(m(json!({"allOf":[{"type":"string"},{"type":"integer"}]})).unwrap(), json!(false)); }
#[test] fn merge_any_member_is_identity_and_own_annotation_wins() {
    assert_eq!(m(json!({"description":"own","allOf":[{"description":"m","type":"string"},{}]})).unwrap(),
               json!({"description":"own","type":"string"})); }
#[test] fn merge_first_member_annotation_wins_without_own() {
    assert_eq!(m(json!({"allOf":[{"title":"a","type":"string"},{"title":"b"}]})).unwrap(), json!({"title":"a","type":"string"})); }
#[test] fn merge_never_member_gives_never() {
    assert_eq!(m(json!({"allOf":[{"type":"string"},false]})).unwrap(), json!(false)); }
#[test] fn merge_properties_union_and_recursive() {
    assert_eq!(m(json!({"allOf":[{"properties":{"a":{"type":"string"}}},{"properties":{"a":{"minLength":2},"b":{"type":"integer"}}}]})).unwrap(),
               json!({"properties":{"a":{"type":"string","minLength":2},"b":{"type":"integer"}}})); }
#[test] fn merge_closed_side_removes_other_names() {
    let v = m(json!({"allOf":[{"properties":{"a":{"type":"string"}},"additionalProperties":false},{"properties":{"b":{"type":"string"}}}]})).unwrap();
    assert_eq!(v, json!({"properties":{"a":{"type":"string"}},"additionalProperties":false})); }
#[test] fn merge_both_closed_allows_the_intersection() {
    let v = m(json!({"allOf":[{"properties":{"a":{},"b":{}},"additionalProperties":false},{"properties":{"b":{},"c":{}},"additionalProperties":false}]})).unwrap();
    assert_eq!(v["properties"].as_object().unwrap().keys().collect::<Vec<_>>(), ["b"]); }
#[test] fn merge_required_is_the_union() {
    let v = m(json!({"allOf":[{"required":["a"]},{"required":["b"]}]})).unwrap();
    assert_eq!(v["required"], json!(["a","b"])); }
#[test] fn merge_unevaluated_flag_is_or() {
    let v = m(json!({"allOf":[{"type":"object"},{"unevaluatedProperties":false}]})).unwrap();
    assert_eq!(v["unevaluatedProperties"], json!(false)); }
#[test] fn merge_array_items_are_merged() { // challenge (c)
    let v = m(json!({"allOf":[
        {"properties":{"l":{"type":"array","items":{"type":"object","properties":{"a":{"type":"string"}}}}}},
        {"properties":{"l":{"type":"array","items":{"properties":{"b":{"type":"integer"}}},"minItems":1}}}]})).unwrap();
    assert_eq!(v["properties"]["l"], json!({"type":"array","minItems":1,"items":{"type":"object","properties":{"a":{"type":"string"},"b":{"type":"integer"}}}})); }
#[test] fn merge_two_any_of_sources_stay_apart() { // challenge (d)
    let s = json!({"allOf":[{"anyOf":[{"const":1},{"const":2}]},{"anyOf":[{"const":3},{"const":4}]}]});
    let root = parse(&s, &s, "#", false);
    let n = merge_all_of(root, &mut Defs::new(&s, false), &mut Budget::new()).unwrap();
    assert_eq!(n.any_of.len(), 2); }
#[test] fn merge_const_and_enum_rows() {
    assert_eq!(m(json!({"allOf":[{"const":"a"},{"const":"a"}]})).unwrap(), json!({"const":"a"}));
    assert_eq!(m(json!({"allOf":[{"const":"a"},{"const":"b"}]})).unwrap(), json!(false));
    assert_eq!(m(json!({"allOf":[{"enum":["a","b"]},{"enum":["b","c"]}]})).unwrap(), json!({"enum":["b"]}));
    assert_eq!(m(json!({"allOf":[{"enum":["a"]},{"enum":["c"]}]})).unwrap(), json!(false));
    assert_eq!(m(json!({"allOf":[{"const":"b"},{"enum":["a","b"]}]})).unwrap(), json!({"const":"b"}));
    assert_eq!(m(json!({"allOf":[{"const":"z"},{"enum":["a","b"]}]})).unwrap(), json!(false)); }
#[test] fn merge_length_limits() {
    assert_eq!(m(json!({"allOf":[{"minLength":1,"maxLength":9,"minItems":0},{"minLength":3,"maxLength":5,"minItems":1}]})).unwrap(),
               json!({"minLength":3,"maxLength":5,"minItems":1})); }
#[test] fn merge_different_patterns_on_a_leaf_give_a_leaf_all_of() { // R2.1 case 52
    assert_eq!(m(json!({"allOf":[{"type":"string","pattern":"^a"},{"pattern":"b$"}]})).unwrap(),
               json!({"type":"string","allOf":[{"pattern":"^a"},{"pattern":"b$"}]})); }
#[test] fn merge_format_without_string_type_is_removed() {
    assert_eq!(m(json!({"allOf":[{"type":"integer","format":"int32"},{"format":"int64"}]})).unwrap(), json!({"type":"integer"})); }
#[test] fn merge_different_patterns_on_an_object_node_give_all_of_error() {
    assert_eq!(m(json!({"allOf":[{"type":["object","string"],"properties":{"a":{"type":"string"}},"pattern":"^a"},{"pattern":"b"}]})).unwrap_err(),
               ("allOf", "#".into())); }
#[test] fn merge_other_keyword_conflict_on_a_leaf_gives_all_of() {
    assert_eq!(m(json!({"allOf":[{"type":"string","x-k":1},{"x-k":2}]})).unwrap(),
               json!({"type":"string","allOf":[{"x-k":1},{"x-k":2}]})); }
#[test] fn merge_object_with_leaf_gives_one_node() { // challenge (b)
    assert_eq!(m(json!({"allOf":[{"type":"object","properties":{"a":{"type":"string"}}},{"type":["object","null"]}]})).unwrap(),
               json!({"type":"object","properties":{"a":{"type":"string"}}})); }
#[test] fn ref_member_is_inlined_and_merge_only_entry_is_removed() { // R2.1 case 14
    let v = upto(&json!({"type":"object","allOf":[{"$ref":"#/$defs/A"},{"properties":{"t":{"const":"x"}}}],
        "$defs":{"A":{"properties":{"x":{"type":"string"}}}}}), 2).unwrap().0;
    assert_eq!(v["properties"].as_object().unwrap().keys().collect::<Vec<_>>(), ["t", "x"]);
    assert!(v.get("$defs").is_none() && v.get("allOf").is_none()); }
#[test] fn ref_composition_is_inlined_and_the_field_description_wins() {
    let v = upto(&json!({"type":"object","properties":{"m":{"$ref":"#/$defs/Money","description":"field"}},
        "$defs":{"Money":{"description":"struct","type":"object","properties":{"c":{"type":"string"}}}}}), 2).unwrap().0;
    assert_eq!(v["properties"]["m"], json!({"description":"field","type":"object","properties":{"c":{"type":"string"}}})); }
#[test] fn def_used_plain_and_merged_is_kept_once_and_inlined_once() { // Review Focus 2
    let v = upto(&json!({"type":"object","properties":{
        "a":{"$ref":"#/$defs/M"},
        "b":{"$ref":"#/$defs/M","properties":{"extra":{"type":"string"}}}},
        "$defs":{"M":{"type":"object","properties":{"x":{"type":"string"}}}}}), 2).unwrap().0;
    assert_eq!(v["properties"]["a"], json!({"$ref":"#/$defs/M"}));
    assert_eq!(v["properties"]["b"]["properties"].as_object().unwrap().keys().collect::<Vec<_>>(), ["extra", "x"]);
    assert_eq!(v["$defs"].as_object().unwrap().len(), 1); }
#[test] fn cases_06_and_07_record_forbidden_names() {
    let s = json!({"type":"object","additionalProperties":false,"allOf":[{"properties":{"a":{"type":"string"}},"required":["a"]},{"properties":{"b":{"type":"string"}},"required":["b"]}]});
    let n = merge_all_of(parse(&s, &s, "#", false), &mut Defs::new(&s, false), &mut Budget::new()).unwrap();
    assert_eq!(n.forbidden, BTreeSet::from(["a".to_owned(), "b".to_owned()])); }
#[test] fn merge_counts_against_the_budget() {
    let s = json!({"allOf":[{"type":"string"},{"minLength":1}]});
    let mut b = Budget::new(); b.add(MAX_CREATED_NODES).unwrap();
    let e = merge_all_of(parse(&s, &s, "#", false), &mut Defs::new(&s, false), &mut b).unwrap_err();
    assert_eq!((e.keyword, e.pointer.as_str()), ("size", "#")); }
```

The three tests that call `upto(.., 2)` need `merge_all_of` in the pipeline. Wire `upto(s, 2)` as `parse`, `merge_all_of` bottom-up, `finish`. Task 7 replaces this with `normalize`.

- [ ] **Step 2: Run the tests to verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::merge`
Expected: compile error, `cannot find function merge_all_of`.

- [ ] **Step 3: Implement `merge.rs` and the bottom-up `merge_all_of` call in `upto(s, 2)`**

- [ ] **Step 4: Run the tests to verify that they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::`
Expected: `test result: ok.`

- [ ] **Step 5: Run the gates of Task 3 Step 5**

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/merge.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/pipeline.rs
git commit -m "fix(providers): SMA-848 merge allOf as a conjunction

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 7: Step 5, distribution and the fixpoint

**Files:**
- Create: `crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/distribute.rs`
- Modify: `.../native_schema/pipeline.rs` (`upto(s, 5)`; `upto(s, 2)` keeps the Task 6 behavior), `.../native_schema/refs.rs` (the cache uses `normalize`), `.../native_schema.rs` (`mod distribute`)

**Interfaces:**
- Consumes: Task 6 (`merge`, `merge_all_of`), Task 5 (`Defs`, `finish`).
- Produces: `pub(super) fn normalize(n: Node, defs: &mut Defs<'_>, budget: &mut Budget, report: &mut Report) -> Result<Node, UnsupportedSchema>` (bottom-up; at each node `merge_all_of`, then distribute; repeat until the node has no non-leaf `all_of` and no source beside value keywords).

Rules (R2.4 step 5):

- Distribute only when the node has a source and a value keyword (see File Structure).
- `P` is the node without its sources and without its annotations. The annotations stay on the result node (Task 8 filters them).
- The new branches are `M(P, B1, B2, ...)`, one per combination, in product order: the branches of the first source, each with the branches of the next source.
- `Any` as a branch is the identity: its result is `P`.
- A branch whose result is `Never` is removed. Its pointer goes into `report.removed_branches`. A product combination is reported as the branch pointers joined with ` + `.
- All branches removed: error `anyOf` at the node origin.
- A source with an `Any` branch on a node with no value keyword: error `schema` at the node origin, `REMEDY_ANY`.
- A branch that is only an `anyOf` stays as it is.
- `unevaluated_closed` moves into each branch before the merge. The result node keeps only its sources and annotations.
- Check the budget before the product. When the branch count of the product alone goes above the remaining budget, stop with `size` before any merge.

- [ ] **Step 1: Write the failing tests in `distribute.rs`**

Helper: `fn n5(s: Value) -> Result<(Value, Vec<String>), (&'static str, String)>` from `upto(&s, 5)`.

```rust
fn flat(branches: Value) -> Value {
    json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"oneOf":branches})
}
#[test] fn open_schemars_case_08_is_distributed() {
    let (v, _) = n5(flat(json!([
        {"properties":{"type":{"type":"string","const":"A"},"x":{"type":"string"}},"required":["type","x"]},
        {"properties":{"type":{"type":"string","const":"B"},"y":{"type":"number"}},"required":["type","y"]}]))).unwrap();
    assert_eq!(v["anyOf"][0]["properties"].as_object().unwrap().keys().collect::<Vec<_>>(), ["id","type","x"]);
    assert_eq!(v["anyOf"][1]["required"], json!(["id","type","y"]));
    assert!(v.get("properties").is_none() && v.get("required").is_none()); }
#[test] fn product_of_two_sources_keeps_input_order() {
    let (v, _) = n5(json!({"type":"object","allOf":[
        {"anyOf":[{"properties":{"a":{"const":1}}},{"properties":{"a":{"const":2}}}]},
        {"anyOf":[{"properties":{"b":{"const":1}}},{"properties":{"b":{"const":2}}}]}]})).unwrap();
    let pairs: Vec<(Value, Value)> = (0..4).map(|i| (v["anyOf"][i]["properties"]["a"]["const"].clone(), v["anyOf"][i]["properties"]["b"]["const"].clone())).collect();
    assert_eq!(pairs, [(json!(1),json!(1)),(json!(1),json!(2)),(json!(2),json!(1)),(json!(2),json!(2))]); }
#[test] fn any_branch_is_the_identity() {
    let (v, _) = n5(json!({"type":"object","properties":{"id":{"type":"string"}},"anyOf":[{"properties":{"x":{"type":"string"}}},{}]})).unwrap();
    assert_eq!(v["anyOf"][1], json!({"type":"object","properties":{"id":{"type":"string"}}})); }
#[test] fn never_branch_is_removed_and_reported() {
    let (v, removed) = n5(json!({"type":"object","oneOf":[{"type":"object","properties":{"a":{"type":"string"}}},{"type":"string"}]})).unwrap();
    assert_eq!(v["anyOf"].as_array().unwrap().len(), 1);
    assert_eq!(removed, ["/oneOf/1"]); }
#[test] fn removed_product_branch_reports_joined_pointers() {
    let (_, removed) = n5(json!({"type":"object","allOf":[
        {"anyOf":[{"type":"object"},{"type":"string"}]},{"oneOf":[{"type":"object"},{"type":"integer"}]}]})).unwrap();
    assert_eq!(removed, ["/allOf/0/anyOf/0 + /allOf/1/oneOf/1", "/allOf/0/anyOf/1 + /allOf/1/oneOf/0", "/allOf/0/anyOf/1 + /allOf/1/oneOf/1"]); }
#[test] fn all_branches_removed_give_any_of_error() {
    assert_eq!(n5(json!({"type":"object","oneOf":[{"type":"string"},{"type":"integer"}]})).unwrap_err(), ("anyOf", "#".into())); }
#[test] fn any_branch_without_value_keywords_gives_schema_error() {
    assert_eq!(n5(json!({"type":"object","properties":{"v":{"anyOf":[{},{"type":"string"}]}}})).unwrap_err(), ("schema", "/properties/v".into())); }
#[test] fn annotations_only_node_is_not_distributed() {
    let (v, _) = n5(json!({"description":"d","anyOf":[{"type":"string"},{"type":"null"}]})).unwrap();
    assert_eq!(v, json!({"description":"d","anyOf":[{"type":"string"},{"type":"null"}]})); }
#[test] fn fixpoint_distributes_a_merge_result_again() { // challenge (e)
    let (v, _) = n5(json!({"type":"object","allOf":[{"properties":{"a":{"type":"string"}}},
        {"anyOf":[{"properties":{"b":{"type":"string"}}},{"properties":{"c":{"type":"string"}}}]}]})).unwrap();
    assert_eq!(v["anyOf"][0]["properties"].as_object().unwrap().keys().collect::<Vec<_>>(), ["a","b"]);
    assert_eq!(v["anyOf"][1]["properties"].as_object().unwrap().keys().collect::<Vec<_>>(), ["a","c"]); }
#[test] fn unevaluated_flag_moves_into_each_branch() { // challenge (f)
    let (v, _) = n5(json!({"type":"object","properties":{"id":{"type":"string"}},"unevaluatedProperties":false,
        "oneOf":[{"properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]})).unwrap();
    assert!(v.get("unevaluatedProperties").is_none());
    assert_eq!(v["anyOf"][0]["unevaluatedProperties"], json!(false));
    assert_eq!(v["anyOf"][1]["unevaluatedProperties"], json!(false)); }
#[test] fn flattened_option_enum_any_branch_is_the_identity() {
    let (v, _) = n5(json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],
        "anyOf":[{"oneOf":[{"properties":{"k":{"const":"A"}},"required":["k"]},{"properties":{"k":{"const":"B"}},"required":["k"]}]},{}]})).unwrap();
    assert_eq!(v["anyOf"][0]["anyOf"].as_array().unwrap().len(), 2);
    assert_eq!(v["anyOf"][1], json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"]})); }
#[test] fn product_guard_stops_a_runaway() {
    let member = json!({"anyOf":(0..8).map(|i| json!({"properties":{format!("p{i}"):{"type":"string"}}})).collect::<Vec<_>>()});
    let s = json!({"type":"object","allOf":vec![member; 6]}); // 8^6 = 262 144 branches
    assert_eq!(n5(s).unwrap_err(), ("size", "#".into())); }
#[test] fn ten_thousand_node_schema_passes_the_guard() { // Review Focus 4
    let props: serde_json::Map<String, Value> = (0..2000).map(|i| (format!("p{i}"), json!({"type":"object","properties":{
        "a":{"type":"string"},"b":{"type":"integer"},"c":{"type":"boolean"},"d":{"type":"null"}}}))).collect();
    assert!(n5(json!({"type":"object","properties":props})).is_ok()); }
```

- [ ] **Step 2: Run the tests to verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::distribute`
Expected: compile error, `cannot find function normalize`.

- [ ] **Step 3: Implement `distribute.rs`; make the `Defs` cache use `normalize`; add `upto(s, 5)` (`parse`, `normalize`, `finish`)**

- [ ] **Step 4: Run the tests to verify that they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::`
Expected: `test result: ok.` `product_guard_stops_a_runaway` ends in less than 5 seconds.

- [ ] **Step 5: Run the gates of Task 3 Step 5**

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/distribute.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/refs.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/pipeline.rs
git commit -m "fix(providers): SMA-848 distribute flattened nodes into their branches

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 8: Steps 6 to 8, annotations, types, closing and `required`

**Files:**
- Create: `crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/close.rs`
- Modify: `.../native_schema/pipeline.rs` (`upto(s, 8)`; `transform` now runs steps 0 to 8), `.../native_schema.rs` (`mod close`)

**Interfaces:**
- Consumes: Task 7 (`normalize`, `Report`), Task 5 (`finish`, `Kept`).
- Produces: `pub(super) fn close(n: Node, position: Position, report: &mut Report) -> Result<Node, UnsupportedSchema>` with
  `#[derive(Clone, Copy, PartialEq, Eq)] pub(super) enum Position { Root, Property { required: bool }, Items, Branch, Entry }`.

Rules (R2.4 steps 6 to 8, R2.5):

- Step 6: on a node with `any_of`, keep only `title`, `description` and `default` beside it. Remove `examples`, `deprecated`, `readOnly` and `writeOnly` there. (`$schema` is already gone after step 1.)
- In a distributed node, the annotations of `P` stay on the `anyOf` node. Each branch keeps its own annotations.
- Step 7: an object keyword with no `type` gives `type: "object"`. A type set without `object` loses its object keywords.
- Step 8: set `closed` on each object node. When the node has no `properties` key, push its origin into `report.closed_free_objects`. Turn `unevaluated_closed` into `closed` when the node has no `all_of` and no source.
- Step 8 `required`: a required name that `properties` does not declare removes `object` from the type set. If the set is then empty, the node is `Never`. Error keyword: `allOf` with `REMEDY_COMPOSITION` when the name is in `forbidden`; else `required` with `REMEDY_REQUIRED`. In `Position::Branch`, remove the branch and report it, as in Task 7.
- Positions: `Any` at `Root`, `Property`, `Items`, and in a source on a node with no value keyword gives `schema` with `REMEDY_ANY`. `Never` at `Root`, `Items` or `Property { required: true }` gives `schema` with `REMEDY_NEVER`. An optional `Never` property is removed from `properties`. A `Never` branch is removed and reported.
- Run `close` on the root and on each kept entry (`Position::Entry`, with the `Root` rules).

- [ ] **Step 1: Write the failing tests in `close.rs`**

Helper: `fn t8(s: Value) -> Result<(Value, Report), (&'static str, String)>` from `upto(&s, 8)`.

```rust
#[test] fn open_schemars_case_08_gives_probe_case_18() {
    let s = json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"oneOf":[
        {"properties":{"type":{"type":"string","const":"A"},"x":{"type":"string"}},"required":["type","x"]},
        {"properties":{"type":{"type":"string","const":"B"},"y":{"type":"number"}},"required":["type","y"]}]});
    let case18 = json!({"anyOf":[
        {"type":"object","properties":{"id":{"type":"string"},"type":{"type":"string","const":"A"},"x":{"type":"string"}},"required":["id","type","x"],"additionalProperties":false},
        {"type":"object","properties":{"id":{"type":"string"},"type":{"type":"string","const":"B"},"y":{"type":"number"}},"required":["id","type","y"],"additionalProperties":false}]});
    assert_eq!(t8(s).unwrap().0, case18); }
#[test] fn cases_06_and_07_as_written_give_all_of_error() {
    let c06 = json!({"allOf":[{"type":"object","properties":{"a":{"type":"string"}},"required":["a"],"additionalProperties":false},
                              {"type":"object","properties":{"b":{"type":"string"}},"required":["b"],"additionalProperties":false}]});
    let c07 = json!({"type":"object","additionalProperties":false,"allOf":[{"properties":{"a":{"type":"string"}},"required":["a"]},
                              {"properties":{"b":{"type":"string"}},"required":["b"]}]});
    assert_eq!(t8(c06).unwrap_err(), ("allOf", "#".into()));
    assert_eq!(t8(c07).unwrap_err(), ("allOf", "#".into())); }
#[test] fn case_01_and_case_13_get_a_type_and_a_close() {
    let v = t8(json!({"type":"object","properties":{"p":{"properties":{"a":{"type":"string"}},"required":["a"]}},"required":["p"]})).unwrap().0;
    assert_eq!(v["properties"]["p"], json!({"type":"object","properties":{"a":{"type":"string"}},"required":["a"],"additionalProperties":false}));
    let v = t8(json!({"type":"object","properties":{"d":{"$ref":"#/$defs/D"}},"$defs":{"D":{"properties":{"a":{"type":"string"}}}}})).unwrap().0;
    assert_eq!(v["$defs"]["D"], json!({"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false})); }
#[test] fn bare_object_is_closed_and_reported() {
    let (v, r) = t8(json!({"type":"object","properties":{"meta":{"type":"object"},"e":{"type":"object","properties":{}}}})).unwrap();
    assert_eq!(v["properties"]["meta"], json!({"type":"object","additionalProperties":false}));
    assert_eq!(v["properties"]["e"], json!({"type":"object","properties":{},"additionalProperties":false}));
    assert_eq!(r.closed_free_objects, ["/properties/meta"]); }
#[test] fn forbidden_required_name_removes_only_object() { // challenge (g)
    let v = t8(json!({"type":"object","properties":{"o":{"allOf":[
        {"type":["object","null"],"additionalProperties":false,"properties":{"a":{"type":"string"}}},
        {"properties":{"b":{"type":"string"}},"required":["b"]}]}}})).unwrap().0;
    assert_eq!(v["properties"]["o"], json!({"type":"null"})); }
#[test] fn standalone_undeclared_required_name_gives_required_error() { // challenge (h)
    assert_eq!(t8(json!({"properties":{"a":{"type":"string"}},"required":["a","b"]})).unwrap_err(), ("required", "#".into())); }
#[test] fn annotations_beside_any_of() {
    let v = t8(json!({"title":"T","description":"D","default":null,"examples":[1],"deprecated":true,"anyOf":[{"type":"string"},{"type":"null"}]})).unwrap().0;
    assert_eq!(v, json!({"title":"T","description":"D","default":null,"anyOf":[{"type":"string"},{"type":"null"}]})); }
#[test] fn distributed_node_keeps_parent_description_on_any_of_and_branch_descriptions() {
    let v = t8(json!({"description":"parent","type":"object","properties":{"id":{"type":"string"}},
        "oneOf":[{"description":"a","properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]})).unwrap().0;
    assert_eq!(v["description"], json!("parent"));
    assert_eq!(v["anyOf"][0]["description"], json!("a"));
    assert!(v["anyOf"][1].get("description").is_none()); }
#[test] fn non_object_type_drops_object_keywords() {
    assert_eq!(t8(json!({"type":"string","properties":{"a":{"type":"string"}},"required":["a"]})).unwrap().0, json!({"type":"string"})); }
#[test] fn never_property_is_removed_when_optional_and_an_error_when_required() {
    let v = t8(json!({"type":"object","properties":{"a":false,"b":{"type":"string"}}})).unwrap().0;
    assert_eq!(v["properties"].as_object().unwrap().keys().collect::<Vec<_>>(), ["b"]);
    assert_eq!(t8(json!({"type":"object","properties":{"a":false},"required":["a"]})).unwrap_err(), ("schema", "/properties/a".into())); }
#[test] fn any_positions_give_schema_error() {
    assert_eq!(t8(json!({})).unwrap_err(), ("schema", "#".into()));
    assert_eq!(t8(json!({"type":"object","properties":{"v":{"description":"d"}}})).unwrap_err(), ("schema", "/properties/v".into()));
    assert_eq!(t8(json!({"type":"object","properties":{"v":{"default":null}}})).unwrap_err(), ("schema", "/properties/v".into()));
    assert_eq!(t8(json!({"type":"object","properties":{"l":{"type":"array","items":true}}})).unwrap_err(), ("schema", "/properties/l/items".into())); }
#[test] fn never_root_and_items_give_schema_error() {
    assert_eq!(t8(json!(false)).unwrap_err(), ("schema", "#".into()));
    assert_eq!(t8(json!({"type":"object","properties":{"l":{"type":"array","items":false}}})).unwrap_err(), ("schema", "/properties/l/items".into())); }
```

- [ ] **Step 2: Run the tests to verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::close`
Expected: compile error, `cannot find function close`.

- [ ] **Step 3: Implement `close.rs`; add `upto(s, 8)`; make `transform` run steps 0 to 8 and fill `NativeSchema` from `Report`**

- [ ] **Step 4: Run the tests to verify that they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::`
Expected: `test result: ok.`

- [ ] **Step 5: Run the gates of Task 3 Step 5**

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/close.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/pipeline.rs
git commit -m "fix(providers): SMA-848 type and close every object node

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 9: Step 9, the invariant check, and the R2.5 rows

**Files:**
- Create: `crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/check.rs`
- Modify: `.../native_schema/pipeline.rs` (`transform` runs `check_subset` last; add `#[cfg(test)] pub(super) fn t(s: &Value) -> NativeSchema`), `.../native_schema.rs` (`mod check`), `close.rs`, `distribute.rs` (end-to-end tests use `t`)

**Interfaces:**
- Consumes: Task 8 (`transform` steps 0 to 8).
- Produces: `pub(crate) fn check_subset(s_prime: &Value) -> Result<(), UnsupportedSchema>`; test helper `t(s) -> NativeSchema` = `transform(s).unwrap()` plus `check_subset(&out.schema).unwrap()`.

`check_subset` checks property 1 of R2.3. It walks the root and each kept root entry one time. It does not follow a kept `$ref`. It checks that the `$ref` is plain, points to a kept entry, is not inside an `allOf`, and that the root has `type: "object"`. A leftover `unevaluatedProperties` gives keyword `unevaluatedProperties` with `REMEDY_STRUCT`. Every other failure gives keyword `internal` with `REMEDY_INTERNAL` and the pointer into S'.

- [ ] **Step 1: Write the failing tests in `check.rs` and the R2.5 row test in `pipeline.rs`**

```rust
fn bad(v: Value) -> (&'static str, String) { let e = check_subset(&v).unwrap_err(); (e.keyword, e.pointer) }

#[test] fn check_accepts_a_kept_ref() {
    assert!(check_subset(&json!({"type":"object","properties":{"m":{"$ref":"#/$defs/M"}},"additionalProperties":false,
        "$defs":{"M":{"type":"object","properties":{},"additionalProperties":false}}})).is_ok()); }
#[test] fn check_rejects_an_open_object() {
    assert_eq!(bad(json!({"type":"object","properties":{"a":{"type":"object","properties":{}}},"additionalProperties":false})), ("internal", "/properties/a".into())); }
#[test] fn check_rejects_an_untyped_object_node() {
    assert_eq!(bad(json!({"properties":{},"additionalProperties":false})), ("internal", "#".into())); }
#[test] fn check_rejects_a_ref_with_a_sibling() {
    assert_eq!(bad(json!({"type":"object","additionalProperties":false,"properties":{"m":{"$ref":"#/$defs/M","description":"x"}},
        "$defs":{"M":{"type":"string"}}})), ("internal", "/properties/m".into())); }
#[test] fn check_rejects_a_ref_in_all_of() {
    assert_eq!(bad(json!({"type":"object","additionalProperties":false,"properties":{"m":{"allOf":[{"$ref":"#/$defs/M"}]}},
        "$defs":{"M":{"type":"string"}}})), ("internal", "/properties/m/allOf/0".into())); }
#[test] fn check_rejects_a_ref_to_a_missing_entry() {
    assert_eq!(bad(json!({"type":"object","additionalProperties":false,"properties":{"m":{"$ref":"#/$defs/X"}}})), ("internal", "/properties/m".into())); }
#[test] fn check_rejects_defs_beside_a_root_any_of() {
    assert_eq!(bad(json!({"anyOf":[{"type":"string"}],"$defs":{"M":{"type":"string"}}})), ("internal", "#".into())); }
#[test] fn check_rejects_nested_defs() {
    assert_eq!(bad(json!({"type":"object","additionalProperties":false,"properties":{"a":{"type":"string","$defs":{}}}})), ("internal", "/properties/a".into())); }
#[test] fn check_rejects_a_non_leaf_all_of_member() {
    assert_eq!(bad(json!({"type":"string","allOf":[{"anyOf":[{"type":"string"}]}]})), ("internal", "/allOf/0".into())); }
#[test] fn check_rejects_a_value_keyword_beside_any_of() {
    assert_eq!(bad(json!({"type":"string","anyOf":[{"type":"string"}]})), ("internal", "#".into())); }
#[test] fn check_rejects_an_error_list_keyword() {
    assert_eq!(bad(json!({"type":"object","additionalProperties":false,"patternProperties":{}})), ("internal", "#".into())); }
#[test] fn check_rejects_a_leftover_unevaluated_properties() {
    assert_eq!(bad(json!({"anyOf":[{"type":"string"}],"unevaluatedProperties":false})).0, "unevaluatedProperties"); }

// pipeline.rs
#[test] fn every_error_row_gives_keyword_pointer_and_prefix() {
    let o = |p: Value| json!({"type":"object","properties":{"p":p}});
    let rows: Vec<(Value, &str, &str)> = vec![
        (o(json!({"type":"object","additionalProperties":{"type":"integer"}})), "additionalProperties", "/properties/p"),
        (o(json!({"patternProperties":{"^a":{}}})), "patternProperties", "/properties/p"),
        (o(json!({"propertyNames":{}})), "propertyNames", "/properties/p"),
        (o(json!({"unevaluatedProperties":true})), "unevaluatedProperties", "/properties/p"),
        (o(json!({"const":{"a":1}})), "const", "/properties/p"),
        (o(json!({"enum":[[1]]})), "enum", "/properties/p"),
        (o(json!({"$ref":"#"})), "$ref", "/properties/p"),
        (o(json!({"prefixItems":[]})), "prefixItems", "/properties/p"),
        (o(json!({"items":[]})), "items", "/properties/p"),
        (o(json!({"additionalItems":{}})), "additionalItems", "/properties/p"),
        (o(json!({"unevaluatedItems":{}})), "unevaluatedItems", "/properties/p"),
        (o(json!({"contains":{}})), "contains", "/properties/p"),
        (o(json!({"minContains":1})), "minContains", "/properties/p"),
        (o(json!({"maxContains":1})), "maxContains", "/properties/p"),
        (o(json!({"dependentRequired":{}})), "dependentRequired", "/properties/p"),
        (o(json!({"dependentSchemas":{}})), "dependentSchemas", "/properties/p"),
        (o(json!({"dependencies":{}})), "dependencies", "/properties/p"),
        (o(json!({"minProperties":1})), "minProperties", "/properties/p"),
        (o(json!({"maxProperties":1})), "maxProperties", "/properties/p"),
        (o(json!({"if":{},"then":{"required":["a"]}})), "then", "/properties/p"),
        (o(json!({"if":{},"else":{"required":["a"]}})), "else", "/properties/p"),
        (o(json!({"description":"any"})), "schema", "/properties/p"),
        (json!({"type":"object","properties":{"p":false},"required":["p"]}), "schema", "/properties/p"),
        (o(json!({"properties":{"a":{"type":"string"}},"required":["b"]})), "required", "/properties/p"),
        (o(json!({"allOf":[{"type":"object","additionalProperties":false},{"properties":{"a":{"type":"string"}},"required":["a"]}]})), "allOf", "/properties/p"),
        (o(json!({"type":"object","oneOf":[{"type":"string"}]})), "anyOf", "/properties/p"),
    ];
    for (s, kw, ptr) in rows {
        let e = transform(&s).unwrap_err();
        assert_eq!((e.keyword, e.pointer.as_str()), (kw, ptr), "{s}");
        assert!(e.to_string().starts_with(ERROR_PREFIX), "{e}");
    }
}
```

The `size` row is covered by `product_guard_stops_a_runaway` (Task 7). The `internal` row is covered by the `check_rejects_*` tests.

- [ ] **Step 2: Run the tests to verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::check`
Expected: compile error, `cannot find function check_subset`.

- [ ] **Step 3: Implement `check.rs`; call it at the end of `transform`; change every end-to-end test of Tasks 7 and 8 that expects `Ok` to also call `check_subset` through `t`**

- [ ] **Step 4: Run the tests to verify that they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema::`
Expected: `test result: ok.`

- [ ] **Step 5: Run the gates of Task 3 Step 5**

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/check.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/pipeline.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/close.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/distribute.rs
git commit -m "fix(providers): SMA-848 check the output schema against the api subset

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 10: Equivalence harness, schemars corpus, determinism and probe evidence

**Files:**
- Create: `crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/{equiv.rs,corpus.rs}`, `crates/paigasus-helikon-providers-anthropic/src/translate/probe_evidence.rs`
- Modify: `crates/paigasus-helikon-providers-anthropic/Cargo.toml` (`[dev-dependencies]` `jsonschema = { workspace = true }`), `.../native_schema.rs` (`#[cfg(test)] mod equiv; #[cfg(test)] mod corpus;`), `.../translate/mod.rs` (`#[cfg(test)] mod probe_evidence;`), `Cargo.lock`

**Interfaces:**
- Consumes: Task 9 (`transform`, `check_subset`).
- Produces:
  `equiv.rs`: `pub(crate) fn relax(s: &Value) -> Value` (applies differences 1 and 2 of R2.3 to S: removes `REMOVED_KEYWORDS`, `minItems` greater than 1, `not`, `if`, `then`, `else`, and renames `oneOf` to `anyOf`; also inside `$defs`);
  `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub(crate) enum Class { Valid, RequiredRemoved, WrongTag, WrongScalar, Null, ExtraProperty, NonObject }`;
  `pub(crate) struct Sample { pub(crate) value: Value, pub(crate) class: Class }`;
  `pub(crate) fn samples(s: &Value, seed: u64) -> Vec<Sample>`;
  `pub(crate) fn assert_equivalent(s: &Value, s_prime: &Value)`;
  `corpus.rs`: `pub(crate) struct CorpusCase { pub(crate) name: &'static str, pub(crate) schema: Value, pub(crate) values: Vec<Value>, pub(crate) deserializes: fn(&Value) -> bool }`;
  `pub(crate) fn case<T: schemars::JsonSchema + serde::Serialize + serde::de::DeserializeOwned>(name: &'static str, values: Vec<T>) -> CorpusCase`;
  `pub(crate) fn corpus() -> Vec<CorpusCase>`; `pub(crate) fn error_corpus() -> Vec<(&'static str, Value, &'static str)>` (name, schema, keyword).

Harness rules:

- `samples` walks S and S' with local `$ref` resolution. It emits one `Valid` candidate per `anyOf` or `oneOf` branch, and each optional property present and absent. For `allOf` it uses the union of the member properties. Scalars: `"a"`, `1`, `1.5`, `true`, `null`, or the first `const` or `enum` value. Arrays have one item. Cap the product at 256 candidates per schema. The seed (`0x5EED_0848`) selects the optional subsets with a small xorshift generator.
- Mutation classes: one required property removed; a `const` tag changed to `"__wrong__"`; a scalar of a wrong type; `null`; one undeclared property `"__extra__": 1`; a non-object value (`"x"`) at an untyped node.
- `assert_equivalent` compiles `relax(S)` and S' with `jsonschema::validator_for`. For the classes `ExtraProperty` and `NonObject` it asserts only "S' accepts implies relax(S) accepts" (differences 3 and 4). For every other class it asserts equal verdicts. It also asserts that every `anyOf` branch of S' accepts at least one `Valid` sample.

Corpus types (`corpus()`, all with `#[derive(Serialize, Deserialize, JsonSchema)]`; give each case every variant, `Some` and `None`):

1. Internally tagged enum `#[serde(tag = "type")]` with a unit, a newtype-struct and a struct variant.
2. Adjacently tagged enum `#[serde(tag = "t", content = "c")]`.
3. Externally tagged enum with unit variants and a struct variant; also as `#[serde(flatten)]` field.
4. Untagged enum, also flattened, and a flattened untagged enum with a variant struct that has `deny_unknown_fields` (assert the removed branch and its pointer).
5. Struct with `#[serde(flatten)]` of a struct, and of an internally tagged enum.
6. Struct with two flattened enums (the product).
7. `Option<flattened internally tagged enum>` and `Option<flattened untagged enum>`.
8. `deny_unknown_fields` struct with a flattened enum (`unevaluatedProperties`).
9. `DenyOptionFlatten`: `deny_unknown_fields` struct with `#[serde(flatten)] x: Option<InternallyTagged>` (Review Focus 5).
10. `Option<u32>`, `Option<Struct>`, `Option<Enum>`, `Vec<u32>`, `Vec<Option<u32>>`, `Result<u32, String>`.
11. `NonZeroI32` field (the `not` removal is difference 1).
12. `BTreeMap<UnitEnum, u32>` (a map with a unit-enum key).
13. `[u32; 3]` field. schemars 1.2.3 emits `items` with `minItems: 3` and `maxItems: 3`, so it works (difference 1).
14. Hand-written `Decimal` shape `{"type": ["string", "number"], "pattern": "^-?[0-9]+(\\.[0-9]+)?$"}` as a property. Its `deserializes` is `|v| v.is_string() || v.is_number()`.

Error corpus (`error_corpus()`): `HashMap<String, u32>` gives `additionalProperties`; `HashMap<u32, u32>` gives `patternProperties`; `struct Node { children: Vec<Node> }` gives `$ref`; `(u32, String)` gives `prefixItems`; a `serde_json::Value` field plain, with a doc comment, with `#[serde(default)]`, and as `Vec<Value>`, each gives `schema`.

- [ ] **Step 1: Write the failing tests**

```rust
// equiv.rs: the harness must find wrong transforms
#[test] #[should_panic] fn harness_detects_a_dropped_branch() {
    let s = json!({"type":"object","properties":{"k":{"enum":["a"]}},"oneOf":[{"properties":{"x":{"type":"string"}}},{"properties":{"y":{"type":"string"}}}]});
    let mut sp = t(&s).schema; sp["anyOf"].as_array_mut().unwrap().pop();
    assert_equivalent(&s, &sp); }
#[test] #[should_panic] fn harness_detects_a_required_intersection() {
    let s = json!({"allOf":[{"type":"object","properties":{"a":{"type":"string"}},"required":["a"]},{"properties":{"b":{"type":"string"}},"required":["b"]}]});
    let mut sp = t(&s).schema; sp["required"] = json!([]);
    assert_equivalent(&s, &sp); }
#[test] fn harness_allows_the_extra_property_direction_only() {
    let s = json!({"type":"object","properties":{"a":{"type":"string"}}});
    assert_equivalent(&s, &t(&s).schema); }

// corpus.rs
#[test] fn corpus_types_transform_and_round_trip() {
    for c in corpus() {
        let out = transform(&c.schema).unwrap_or_else(|e| panic!("{}: {e}", c.name));
        check_subset(&out.schema).unwrap_or_else(|e| panic!("{}: {e}", c.name));
        assert_equivalent(&c.schema, &out.schema);
        let sp = jsonschema::validator_for(&out.schema).unwrap();
        let s = jsonschema::validator_for(&c.schema).unwrap();
        for v in &c.values { assert!(sp.is_valid(v), "{}: S' rejects {v}", c.name); }
        for smp in samples(&out.schema, 0x5EED_0848) {
            if sp.is_valid(&smp.value) && s.is_valid(&smp.value) {
                assert!((c.deserializes)(&smp.value), "{}: {} does not deserialize", c.name, smp.value);
            }
        }
    }
}
#[test] fn flattened_untagged_deny_unknown_fields_reports_the_removed_branch() {
    let c = corpus().into_iter().find(|c| c.name == "flattened_untagged_deny").unwrap();
    assert_eq!(transform(&c.schema).unwrap().removed_branches.len(), 1); }
#[test] fn error_corpus_gives_its_keyword() {
    for (name, s, kw) in error_corpus() { assert_eq!(transform(&s).unwrap_err().keyword, kw, "{name}"); } }
#[test] fn transform_is_deterministic() {
    for c in corpus() {
        let a = serde_json::to_vec(&transform(&c.schema).unwrap().schema).unwrap();
        let b = serde_json::to_vec(&transform(&c.schema).unwrap().schema).unwrap();
        assert_eq!(a, b, "{}", c.name);
    } }
```

In `flattened_untagged_deny_unknown_fields_reports_the_removed_branch`, replace `len() == 1` with the exact pointer once the builder has printed the schemars output. The pointer is the `anyOf` or `oneOf` branch of the `deny_unknown_fields` variant.

```rust
// probe_evidence.rs (Anthropic only)
#[test] fn probe_values_match_s_and_s_prime() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/superpowers/probes/2026-12-11-sma-848-closed-schema");
    if !dir.exists() { eprintln!("probe folder missing - skipping"); return; }
    // Read cases2.jsonl + cases3.jsonl (cases 15..=55) with out-anthropic/NNN.json,
    // cases4.jsonl (56..=58) with out-anthropic-cases4/NNN.json, and
    // cases2+3+4 with out-bedrock/NNN.json. Skip a body without a 200 value.
    // For each value: S must accept it, except cases 19 and 51, which S must reject.
    // When transform(S) is Ok, S' must give the same verdict as S.
}
```

Parse the text of a direct API body from `content[].text`; parse a Bedrock body from `output.message.content[].text`. Count the checked values and assert the count is at least 30.

- [ ] **Step 2: Run the tests to verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::`
Expected: compile error, `cannot find function assert_equivalent`.

- [ ] **Step 3: Add the dev-dependency and implement `equiv.rs`, `corpus.rs` and `probe_evidence.rs`**

Then run: `git diff Cargo.lock`
Expected: only a `"jsonschema",` line in the dependency list of `paigasus-helikon-providers-anthropic`. No new `[[package]]` block.

- [ ] **Step 4: Run the tests to verify that they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::`
Expected: `test result: ok.` If a corpus case fails, fix the transform, not the test. Report any fix that changes a rule of R2.4 to the coordinator before you commit.

- [ ] **Step 5: Run the gates of Task 3 Step 5**

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/Cargo.toml Cargo.lock crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/equiv.rs crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/corpus.rs crates/paigasus-helikon-providers-anthropic/src/translate/probe_evidence.rs crates/paigasus-helikon-providers-anthropic/src/translate/mod.rs
git commit -m "test(providers): SMA-848 check schema equivalence on a schemars corpus

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 11: Anthropic wiring, old-code removal and notices

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs` (remove the old code and tests; new module doc; `native_output_schema`)
- Modify: `crates/paigasus-helikon-providers-anthropic/src/translate/response_format.rs:66-121` (`NativePlan`, `plan_native`)
- Modify: `crates/paigasus-helikon-providers-anthropic/src/translate/mod.rs:42-80` (`PreparedRequest`, `build_body`) and its tests near lines 2105-2320
- Modify: `crates/paigasus-helikon-providers-anthropic/src/policy.rs` (`NativeNotice`, `SchemaPointers`, `note_all`)
- Modify: `crates/paigasus-helikon-providers-anthropic/src/fallback.rs` (lazy native body)
- Modify: `crates/paigasus-helikon-providers-anthropic/src/model.rs:110-140` (`invoke`)
- Modify: `crates/paigasus-helikon-providers-anthropic/src/lib.rs:38-60` (`# Errors`)
- Test: `crates/paigasus-helikon-providers-anthropic/tests/forced_choice_fallback.rs`

**Interfaces:**
- Consumes: Task 9 (`transform`), Task 10 (test modules).
- Produces:
  `pub(crate) fn native_output_schema(schema: &Value) -> Result<NativeSchema, UnsupportedSchema>` (calls `pipeline::transform`); `pub(crate) use` of `NativeSchema`, `UnsupportedSchema`, `ERROR_PREFIX`;
  `NativeNotice::{BranchesRemoved, FreeObjectClosed}` (unit variants; `warned` becomes `[AtomicBool; 5]`);
  `#[derive(Debug, Clone, Default, PartialEq, Eq)] pub(crate) struct SchemaPointers { pub(crate) removed_branches: Vec<String>, pub(crate) closed_free_objects: Vec<String> }` in `policy.rs`;
  `pub(crate) fn note_all(&self, notices: &[NativeNotice], pointers: &SchemaPointers, model_id: &str)`;
  `NativePlan.schema_pointers` and `PreparedRequest.schema_pointers: SchemaPointers`;
  `pub(crate) fn plan_native(..) -> Result<NativePlan, ModelError>`;
  `send_with_fallback<T, N, S, Fut>(policy, model_id, first: PreparedRequest, native: Option<N>, send: S)` with `N: FnOnce() -> Result<PreparedRequest, ModelError>`.

Decisions:

- `plan_native` maps the transform error with `ModelError::Other(anyhow::Error::new(e))`. The two existing string errors become `ModelError::Other(anyhow::anyhow!(m))` inside `plan_native`.
- `plan_native` pushes `BranchesRemoved` when `removed_branches` is not empty, and `FreeObjectClosed` when `closed_free_objects` is not empty.
- Notice texts (exact): `BranchesRemoved` gives `native output removed schema branches that accept no value`. `FreeObjectClosed` gives `native output closed an object schema that declares no properties; it accepts only {}`. `note_all` logs the pointer list as the field `pointers` (joined with `, `), one time per handle and kind.
- `invoke` builds the native body lazily (R2.6, the builder's call). It moves `request` and a clone of `self.cfg` into the closure. The forced path then never runs the transform. Remove `drop(request)`.
- Remove `#[cfg_attr(not(test), allow(dead_code))]` from the `mod` lines.
- The `///` doc of `native_output_schema` has no provider name: `Rewrite a raw JSON schema into the closed form that native structured output accepts.` plus a `# Errors` line that names `UnsupportedSchema` and the prefix.
- Module doc (`//!`): replace the rule list with a short list of steps 0 to 9 of R2.4 and the error keywords of R2.5. Keep the provider name in the first `//!` line and in the "Copied from" line.

Old tests of `native_schema.rs`, per R2.2:

Delete these 52 tests (they assert the wrong "stays open" or pass-through invariant, or a composition rule that Tasks 6 and 7 now test):
`native_schema_properties_next_to_one_of_stay_open`, `native_schema_object_next_to_one_of_without_properties_stays_open`, `native_schema_passes_through_unsafe_shapes`, `native_schema_one_of_next_to_any_of_keeps_both`, `native_schema_schemars_hashmap_field_passes_through`, `native_schema_schemars_recursive_type_passes_through`, `native_schema_all_of_members_stay_open`, `native_schema_merged_one_of_branches_stay_open`, `native_schema_nested_property_under_all_of_stays_open`, `native_schema_objects_below_const_and_enum_stay_open`, `native_schema_shared_nested_property_under_all_of_stays_open`, `native_schema_tuple_items_array_is_kept`, `native_schema_properties_with_pattern_properties_not_closed`, `all_of_ref_targets_stay_open`, `ref_target_used_only_outside_all_of_stays_closed`, `ref_target_opened_transitively`, `cyclic_refs_terminate`, `shared_flattened_property_stays_open`, `shared_flattened_property_from_one_of`, `shared_flattened_property_ref_opens_target`, `flattened_untagged_ref_branches_open_their_targets`, `internally_tagged_ref_branches_stay_open`, `deep_ref_opens_the_whole_entry`, `dangling_and_non_local_refs_change_nothing`, `ref_beside_all_of_opens_target`, `ref_beside_any_of_opens_target`, `flattened_ref_branch_shares_property_name`, `ref_composition_own_property_shared_with_target_stays_open`, `flattened_inline_branches_without_shared_names_stay_closed`, `all_of_member_shares_own_property_name`, `all_of_ref_target_shares_own_property_name`, `unknown_component_names_open_all_own_properties`, `branch_property_shared_with_own_ref_target_stays_open`, `branch_property_shared_with_all_of_member_stays_open`, `unknown_all_of_member_opens_all_branch_properties`, `unknown_any_of_branch_opens_all_own_properties`, `alias_definition_is_not_known`, `one_of_inside_a_member_declares_names`, `nested_any_of_branch_keeps_shared_property_open`, `const_component_opens_own_properties`, `non_clashing_inline_component_keeps_own_property_closed`, `unknown_member_opens_nested_branch_properties`, `array_with_all_of_keeps_items_open`, `known_composition_keeps_unrelated_parts_closed`, `array_with_any_of_keeps_items_open`, `array_with_ref_beside_items_stays_open`, `array_with_any_of_branch_items_stays_open`, `array_with_all_of_member_items_stays_open`, `ref_target_items_and_branch_items_stay_open`, `all_of_member_items_and_branch_items_stay_open`, `one_part_with_items_keeps_branch_items_closed`, `required_beside_any_of_keeps_branch_open`.

Keep these 24 tests. Change each call to the helper `t(&x).schema`. When an expected value conflicts with R2.4, change the expected value to the R2.4 output and name the test in the commit body:
`native_schema_adds_additional_properties_false_to_object_nodes`, `native_schema_renames_one_of_to_any_of`, `native_schema_removes_numeric_limits`, `native_schema_removes_max_items_and_unique_items`, `native_schema_removes_min_items_above_one_keeps_zero_and_one`, `native_schema_removes_not_if_then_else`, `native_schema_keeps_other_keywords`, `native_schema_closes_object_when_required_names_are_declared`, `native_schema_recurses_into_subschemas`, `native_schema_keeps_property_names_and_values_that_match_keywords`, `native_schema_schemars_unit_enum_with_docs`, `native_schema_schemars_option_enum`, `native_schema_schemars_option_struct`, `native_schema_schemars_u32_fields`, `plain_ref_from_closed_property_keeps_target_closed`, `ref_pointer_escapes_are_decoded`, `definitions_keyword_also_handled`, `option_struct_root_keeps_target_closed`, `non_root_defs_with_forced_name_stay_closed`, `plain_ref_property_keeps_target_closed`, `plain_array_of_struct_keeps_target_closed`, `option_vec_of_struct_keeps_items_target_closed`, `vec_of_option_and_vec_of_vec_stay_closed`, `option_struct_root_without_required_keeps_target_closed`.

Expected count after this task: 52 deleted, 24 kept, 76 total before.

- [ ] **Step 1: Write the failing tests**

`tests/forced_choice_fallback.rs` (reuse `model`, `request`, `mount_rejection_once`, `mount_sse`, `collect`, `bodies`, `is_forced`; the rule B model id is the id that `rule_b_falls_back_to_native_once` uses):

```rust
#[derive(schemars::JsonSchema)]
#[allow(dead_code)]
struct Totals { totals: std::collections::HashMap<String, u32> }
fn map_format() -> ResponseFormat {
    ResponseFormat::JsonSchema { name: "totals".into(), schema: serde_json::to_value(schemars::schema_for!(Totals)).unwrap(), strict: true }
}
const PREFIX: &str = "the output schema has no form that native structured output accepts:";

#[tokio::test] async fn native_handle_with_map_schema_fails_before_any_request() {
    let server = MockServer::start().await;
    let m = model(&server, "claude-sonnet-5-5");
    let mut req = request(vec![]); req.model_settings.response_format = Some(map_format());
    let err = m.invoke(req, CancellationToken::new()).await.err().expect("invoke must fail");
    let text = err.to_string();
    assert!(text.starts_with(PREFIX), "{text}");
    assert!(text.contains("`additionalProperties` at /properties/totals"), "{text}");
    assert_eq!(bodies(&server).await.len(), 0); }
#[tokio::test] async fn rule_b_handle_with_map_schema_yields_the_schema_error_after_one_request() {
    let server = MockServer::start().await; mount_rejection_once(&server).await;
    let m = model(&server, RULE_B_MODEL_ID);
    let mut req = request(vec![]); req.model_settings.response_format = Some(map_format());
    let events = collect(&m, req).await;
    let errs: Vec<String> = events.iter().filter_map(|e| e.as_ref().err().map(|e| e.to_string())).collect();
    assert_eq!(errs.len(), 1); assert!(errs[0].starts_with(PREFIX), "{}", errs[0]);
    let sent = bodies(&server).await;
    assert_eq!(sent.len(), 1); assert!(is_forced(&sent[0])); }
#[tokio::test] async fn forced_handle_with_map_schema_sends_the_forced_request() { // Review Focus 1
    let server = MockServer::start().await; mount_sse(&server, FORCED_TOOL_SSE).await;
    let m = model(&server, RULE_B_MODEL_ID);
    let mut req = request(vec![]); req.model_settings.response_format = Some(map_format());
    let events = collect(&m, req).await;
    assert!(events.iter().all(|e| e.as_ref().map_or_else(|e| !e.to_string().starts_with(PREFIX), |_| true)));
    let sent = bodies(&server).await;
    assert_eq!(sent.len(), 1); assert!(is_forced(&sent[0])); }
```

`FORCED_TOOL_SSE` is the SSE fixture that the existing forced-path test in this file uses. Use its real name.

`src/fallback.rs` tests: change `Some(Ok(native(..)))` to `Some(|| Ok(native(..)))` and `None` to `None::<fn() -> Result<PreparedRequest, ModelError>>`. Add:

```rust
#[tokio::test] async fn native_body_is_not_built_without_a_fallback() {
    let built = std::cell::Cell::new(false);
    let policy = ForcedChoicePolicy::without_static_rule(false);
    let r = send_with_fallback(&policy, "m", forced(vec![]), Some(|| { built.set(true); Ok(native(vec![])) }),
        |_b| async { Ok::<_, SendFailure>(()) }).await;
    assert!(r.is_ok()); assert!(!built.get()); }
```

`src/policy.rs`:

```rust
#[test] fn pointer_notices_have_text_and_are_logged_once() {
    let p = ForcedChoicePolicy::without_static_rule(false);
    assert_eq!(p.notice_text(NativeNotice::BranchesRemoved), "native output removed schema branches that accept no value");
    assert_eq!(p.notice_text(NativeNotice::FreeObjectClosed), "native output closed an object schema that declares no properties; it accepts only {}");
    assert!(p.first_notice(NativeNotice::BranchesRemoved)); assert!(!p.first_notice(NativeNotice::BranchesRemoved));
    assert!(p.first_notice(NativeNotice::FreeObjectClosed)); }
```

`src/translate/response_format.rs` tests:

```rust
#[test] fn plan_native_returns_the_schema_error() {
    let rf = ResponseFormat::JsonSchema { name: "m".into(), schema: json!({"type":"object","additionalProperties":{"type":"integer"}}), strict: true };
    let e = plan_native(Some(&rf), None, &[]).err().unwrap();
    assert!(e.to_string().starts_with(ERROR_PREFIX)); }
#[test] fn plan_native_reports_a_closed_free_object() {
    let rf = ResponseFormat::JsonSchema { name: "m".into(), schema: json!({"type":"object","properties":{"meta":{"type":"object"}}}), strict: true };
    let p = plan_native(Some(&rf), None, &[]).unwrap();
    assert_eq!(p.notices, vec![NativeNotice::FreeObjectClosed]);
    assert_eq!(p.schema_pointers.closed_free_objects, ["/properties/meta"]); }
```

- [ ] **Step 2: Run the tests to verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --all-features`
Expected: compile errors (`no variant BranchesRemoved`, wrong type of `native`).

- [ ] **Step 3: Implement the wiring and remove the old code; triage the old tests as listed**

Run: `grep -c '#\[test\]' crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs`
Expected: `24`.

- [ ] **Step 4: Run the tests to verify that they pass**

Run: `cargo test -p paigasus-helikon-providers-anthropic --all-features`
Expected: every `test result:` line says `ok`.

- [ ] **Step 5: Run the gates of Task 3 Step 5, and the docs gate for the crate**

```bash
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-anthropic --all-features --no-deps
```

Expected: `Finished`, no warning.

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/translate/native_schema.rs crates/paigasus-helikon-providers-anthropic/src/translate/response_format.rs crates/paigasus-helikon-providers-anthropic/src/translate/mod.rs crates/paigasus-helikon-providers-anthropic/src/policy.rs crates/paigasus-helikon-providers-anthropic/src/fallback.rs crates/paigasus-helikon-providers-anthropic/src/model.rs crates/paigasus-helikon-providers-anthropic/src/lib.rs crates/paigasus-helikon-providers-anthropic/tests/forced_choice_fallback.rs
git commit -m "fix(providers): SMA-848 send the closed native schema on anthropic

The early error comes before any request. The forced path does not
run the transform.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 12: Bedrock copy, copy-sync script and Bedrock wiring

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/native_schema.rs` (replace with the Anthropic copy; keep the Bedrock `//!` lines)
- Create: `crates/paigasus-helikon-providers-bedrock/src/translate/native_schema/` (copies of all Anthropic files of the directory)
- Modify: `crates/paigasus-helikon-providers-bedrock/Cargo.toml` (`jsonschema = { workspace = true }` in `[dev-dependencies]`), `Cargo.lock`
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/native.rs:47-200` (`build_native`, `json_schema_output_config`)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs:40-60` (`PreparedConverse.schema_pointers`) and its tests near line 1790
- Modify: `crates/paigasus-helikon-providers-bedrock/src/policy.rs`, `crates/paigasus-helikon-providers-bedrock/src/fallback.rs`, `crates/paigasus-helikon-providers-bedrock/src/lib.rs` (new `# Errors` section)
- Create: `scripts/check-native-schema-sync.sh`
- Modify: `.github/workflows/ci.yml` (`fmt` job), `CONTRIBUTING.md` (gate list), `CLAUDE.md` (gate list)

**Interfaces:**
- Consumes: Task 11 (the whole Anthropic module, `SchemaPointers`, notice kinds and texts).
- Produces: the same items in the Bedrock crate; `fn json_schema_output_config(name: &str, schema: &Value) -> Result<(OutputConfig, SchemaPointers), ModelError>`; `PreparedConverse.schema_pointers: SchemaPointers`.

Script rules (`scripts/check-native-schema-sync.sh`, `set -euo pipefail`):

- The pairs are `src/translate/native_schema.rs` and every file under `src/translate/native_schema/` of the two crates.
- Fail when the two file lists differ.
- For each pair, remove the lines that match `^[[:space:]]*//!` and compare the rest with `diff -u`.
- Print `native schema copies are in sync (N files)` on success. Exit 1 with the `diff` output on failure.

- [ ] **Step 1: Copy the module and write the script**

```bash
cp crates/paigasus-helikon-providers-anthropic/src/translate/native_schema/*.rs crates/paigasus-helikon-providers-bedrock/src/translate/native_schema/
```

Copy the non-`//!` lines of `native_schema.rs` by hand. Keep the Bedrock `//!` lines: "Schema rewrite for the Bedrock native structured output." and the "Copied from" line. In the `//!` text of the Bedrock copy, write "Bedrock" in place of "the direct Anthropic API".

Run: `bash scripts/check-native-schema-sync.sh`
Expected: `native schema copies are in sync (12 files)` (the count is 1 plus the number of files in the directory).

- [ ] **Step 2: Prove that the script finds a difference**

Add the line `// sync-test` to the end of `crates/paigasus-helikon-providers-bedrock/src/translate/native_schema/node.rs`.
Run: `bash scripts/check-native-schema-sync.sh; echo "exit=$?"`
Expected: a `diff` that shows `+// sync-test`, then `exit=1`.
Remove the line again. Run the script again. Expected: the success line.

- [ ] **Step 3: Write the failing Bedrock tests**

`src/translate/mod.rs` tests:

```rust
#[test] fn native_map_schema_fails_and_forced_map_schema_builds() { // Review Focus 1
    let mut req = structured_request(); // existing helper with a JsonSchema format; use its real name
    req.model_settings.response_format = Some(ResponseFormat::JsonSchema { name: "m".into(),
        schema: json!({"type":"object","properties":{"m":{"type":"object","additionalProperties":{"type":"integer"}}}}), strict: false });
    let cfg = make_cfg("global.anthropic.claude-sonnet-5-5");
    let e = build_request(&cfg, &req, OutputPath::Native).err().unwrap();
    assert!(e.to_string().starts_with("the output schema has no form that native structured output accepts:"), "{e}");
    assert!(build_request(&cfg, &req, OutputPath::ForcedTool).is_ok()); }
#[test] fn native_request_reports_a_closed_free_object() {
    // JsonSchema {"type":"object","properties":{"meta":{"type":"object"}}} on the native path
    // assert p.notices == vec![NativeNotice::FreeObjectClosed]
    // assert p.schema_pointers.closed_free_objects == ["/properties/meta"]
}
```

`src/fallback.rs` tests:

```rust
#[test] fn rebuild_schema_error_is_returned_after_the_rejection() {
    // first: transaction_request() built on ForcedTool; send: returns rejected() once, counts calls
    // rebuild: |_| Err(ModelError::Other(anyhow::Error::new(UnsupportedSchema {
    //     keyword: "additionalProperties", pointer: "/properties/m".into(), remedy: REMEDY_MAP })))
    // assert: result is Err and its text starts with ERROR_PREFIX
    // assert: policy.path() == OutputPath::Native
    // assert: send count == 1
}
```

`src/policy.rs`: the same `pointer_notices_have_text_and_are_logged_once` test as Task 11.

- [ ] **Step 4: Run the tests to verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --all-features`
Expected: compile errors in `native.rs` (`native_output_schema` returns a `Result`).

- [ ] **Step 5: Implement the Bedrock wiring**

`json_schema_output_config` maps the error with `ModelError::Other(anyhow::Error::new(e))`. `build_native` pushes the two notice kinds and fills `schema_pointers`. `send_with_fallback` calls `policy.note_all(&first.notices, &first.schema_pointers, model_id)` and the same for `second`. Add a `# Errors` section to the crate doc of `lib.rs`: one paragraph that names the early error, its prefix, and that it comes before any request on the native path.

- [ ] **Step 6: Add the CI step and the gate lists**

In `.github/workflows/ci.yml`, job `fmt`, after the step "Check that a breaking bump reaches every dependent", add:

```yaml
      - name: Check that the native schema copies are in sync
        run: bash scripts/check-native-schema-sync.sh
```

In `CONTRIBUTING.md` and in the command block of `CLAUDE.md`, add the line `bash scripts/check-native-schema-sync.sh  # the two native_schema copies match (fmt runs it)`.

- [ ] **Step 7: Run the tests and the gates**

```bash
bash scripts/check-native-schema-sync.sh
cargo fmt --all -- --check
cargo clippy -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --all-features
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-bedrock --all-features --no-deps
git diff Cargo.lock
```

Expected: the sync line; no `fmt` output; `clippy` and `doc` end with `Finished`; every `test result:` line says `ok`; `Cargo.lock` gains only a `"jsonschema",` line in the Bedrock package.

- [ ] **Step 8: Commit (two commits)**

```bash
git add crates/paigasus-helikon-providers-bedrock/src/translate/native_schema.rs crates/paigasus-helikon-providers-bedrock/src/translate/native_schema crates/paigasus-helikon-providers-bedrock/Cargo.toml Cargo.lock crates/paigasus-helikon-providers-bedrock/src/translate/native.rs crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs crates/paigasus-helikon-providers-bedrock/src/policy.rs crates/paigasus-helikon-providers-bedrock/src/fallback.rs crates/paigasus-helikon-providers-bedrock/src/lib.rs
git commit -m "fix(providers): SMA-848 send the closed native schema on bedrock

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
git add scripts/check-native-schema-sync.sh .github/workflows/ci.yml CONTRIBUTING.md CLAUDE.md
git commit -m "ci(workflows): SMA-848 check that the native schema copies stay in sync

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 13: Live tests on both crates

The builder writes the tests and runs the offline gates. Sven runs the live tests, because they need keys.

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/src/live_round_trip.rs`
- Modify: `crates/paigasus-helikon-providers-bedrock/tests/live.rs`
- Modify: `crates/paigasus-helikon-providers-bedrock/src/live_round_trip.rs` (the corpus test needs `pub(crate)` access)

**Interfaces:**
- Consumes: Task 10 (`corpus()`, `relax`), Tasks 11 and 12 (`native_output_schema`).
- Produces: `#[ignore]` tests only.

New tests (all `#[tokio::test] #[ignore]`, `claude-sonnet-5-5` or `BEDROCK_MODEL_ID`, `max_output_tokens = Some(2000)`):

| Crate | Test | Asserts |
| --- | --- | --- |
| Anthropic | `live_flattened_struct_and_enum_native` | A struct with a flattened struct and a flattened internally tagged enum deserializes. Both thinking configurations of `thinking_configs()`. |
| Anthropic | `live_adjacently_and_externally_tagged_native` | Both enums deserialize. |
| Anthropic | `live_native_corpus` | For each `corpus()` case: no stream error, finish reason is not `FinishReason::Length`, S' and `relax(S)` accept the value, and the value deserializes into the type. |
| Bedrock `tests/live.rs` | `native_output_flattened_struct_and_enum` | As the Anthropic test of the same shape. |
| Bedrock `tests/live.rs` | `native_output_adjacently_and_externally_tagged` | As the Anthropic test. |
| Bedrock `src/live_round_trip.rs` | `live_native_corpus` | As the Anthropic corpus test. Build the model as `model.rs::live_rule_b_learns_native_output_after_rejection` does. |

The corpus test checks `relax(S)` and the type, not raw S. A model value can break a limit that the transform removed (difference 1). The API does not enforce the removed limit. The existing tests `live_internally_tagged_enum_native`, `native_output_internally_tagged_enum` and `live_rule_b_learns_native_output_after_rejection` stay unchanged.

- [ ] **Step 1: Write the tests**

- [ ] **Step 2: Verify that they compile and are ignored**

```bash
cargo test -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --all-features -- --list 2>/dev/null | grep -E 'live_native_corpus|flattened_struct_and_enum|tagged_native|externally_tagged'
cargo test -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --all-features
```

Expected: six test names listed; every `test result:` line says `ok` with the new tests counted as `ignored`.

- [ ] **Step 3: Ask Sven to run the live tests**

```bash
ANTHROPIC_API_KEY=... cargo test -p paigasus-helikon-providers-anthropic --all-features live_ -- --ignored --nocapture
eval "$(aws configure export-credentials --profile maip-dev-admin --format env)"
BEDROCK_MODEL_ID=global.anthropic.claude-sonnet-5-5 cargo test -p paigasus-helikon-providers-bedrock --all-features native_output -- --ignored --nocapture
BEDROCK_MODEL_ID=global.anthropic.claude-sonnet-5-5 cargo test -p paigasus-helikon-providers-bedrock --all-features live_ -- --ignored --nocapture
```

Expected: every test passes. A failed corpus case is a property-1 failure against the real API. Stop and report the case, the schema S' and the API error to the coordinator. Do not weaken the test.

- [ ] **Step 4: Run the gates of Task 3 Step 5**

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/live_round_trip.rs crates/paigasus-helikon-providers-bedrock/tests/live.rs crates/paigasus-helikon-providers-bedrock/src/live_round_trip.rs
git commit -m "test(providers): SMA-848 add live tests for closed native schemas

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 14: Docs

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/README.md:69-97` (native schema section)
- Modify: `crates/paigasus-helikon-providers-bedrock/README.md:112-135` (native structured output section)
- Modify: `docs/book/src/concepts/model-providers.md:174-185` (Anthropic) and `:258-285` (Bedrock)
- Check: `docs/book/src/concepts/structured-output-builder.md:150-160`

**Interfaces:**
- Consumes: Tasks 1, 11 and 12 (measured probe results, error prefix, notice texts).
- Produces: none.

Content of each README (R2.9). Remove the "keep open" text completely. Then state, in STE:

1. The adapter closes every object (`additionalProperties: false`) and gives each object node `type: "object"`.
2. It merges `allOf`, and copies the fields of a flattened parent into each variant.
3. It keeps a plain `$ref` to a root definition when the root is an object, and inlines the other refs.
4. The four differences of R2.3, each in one sentence.
5. A table of types:

   | Output type | Native path |
   | --- | --- |
   | Struct, `Option<T>`, `Vec<T>`, enums (all four serde tags), `#[serde(flatten)]` | Works |
   | Map with a unit-enum key | Works |
   | `[T; N]` | Works; the length is not enforced |
   | `HashMap<String, V>`, `HashMap<u32, V>` | Early error |
   | Recursive type | Early error |
   | `serde_json::Value` | Early error |
   | Tuple | Early error |

6. The early error comes before any request. Its text starts with the prefix. The same types still work on the forced path.
7. The two `warn!` notices (removed branches, closed free object), each logged once per handle.
8. The API limits of R2.5.1: 16 union-typed properties (`Option<T>` counts), 24 optional properties, the grammar size, and 10 000 subschemas. A flattened enum copies the parent fields into each variant. State the measured results of cases 56, 57 and 58 for the crate's own provider (Task 1).

`model-providers.md`: the Anthropic and Bedrock native paragraphs get items 1, 6 and 8 in short form, and a link to the README of the crate.

`structured-output-builder.md`: check the sentence "On the native path, Anthropic rewrites the schema into the form that the API accepts." Add "and Bedrock" and "or gives an early error" if the sentence does not match the new rules.

- [ ] **Step 1: Write the doc changes**

- [ ] **Step 2: Lint and build**

```bash
npx markdownlint-cli2 crates/paigasus-helikon-providers-anthropic/README.md crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md docs/book/src/concepts/structured-output-builder.md
mdbook build docs/book
cargo test -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --doc --all-features
```

Expected: `Summary: 0 issues in 0 files`, and the `Finding:` line names the four paths; `mdbook` finishes with no `ERROR` or `WARN` line; doc tests say `ok`.

- [ ] **Step 3: Commit (two commits)**

```bash
git add crates/paigasus-helikon-providers-anthropic/README.md crates/paigasus-helikon-providers-bedrock/README.md
git commit -m "docs(readme): SMA-848 document closed native schemas and the early error

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
git add docs/book/src/concepts/model-providers.md docs/book/src/concepts/structured-output-builder.md
git commit -m "docs(docs): SMA-848 describe closed native schemas in the book

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 15: Mutation check and the full gate list

**Files:**
- No new files. The mutation results go into the PR body (Step 4).

**Interfaces:**
- Consumes: all earlier tasks, committed.
- Produces: the mutation record and a clean gate run.

- [ ] **Step 1: Confirm a clean tree**

Run: `git status --short`
Expected: no line for a tracked file. (Untracked `.env` or `.claude` lines are not part of the work. Do not stage them.)

- [ ] **Step 2: Run each mutation in the Anthropic copy**

For each row: make the edit, run the command, record the failed tests, then run `git restore --source=HEAD -- <file>` and `git diff --quiet && echo clean`.

| Mutation | File | Test that must fail |
| --- | --- | --- |
| `required` intersection in place of the union | `merge.rs` | `merge_required_is_the_union`, `corpus_types_transform_and_round_trip` |
| Drop the last branch of each distribution | `distribute.rs` | `product_of_two_sources_keeps_input_order`, `corpus_types_transform_and_round_trip` |
| Reverse the product order | `distribute.rs` | `product_of_two_sources_keeps_input_order` |
| No fixpoint (distribute one time only) | `distribute.rs` | `fixpoint_distributes_a_merge_result_again` |
| Plain type-set intersection (no `number` contains `integer`) | `node.rs` | `typeset_intersection_number_contains_integer`, `merge_type_number_and_integer_gives_integer` |
| `{}` branch gives an error in place of the identity | `distribute.rs` | `flattened_option_enum_any_branch_is_the_identity`, `any_branch_is_the_identity` |

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::native_schema`
Expected for each mutation: `test result: FAILED` with the listed tests among the failures. If a mutation passes, add the missing test in the task that owns the code, commit it, and run the row again.

- [ ] **Step 3: Run the full CLAUDE.md gate list**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
DOC_COVERAGE_THRESHOLD=80 NIGHTLY_CHANNEL=nightly-2026-05-01 bash scripts/check-doc-coverage.sh
npx markdownlint-cli2 crates/paigasus-helikon-providers-anthropic/README.md crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md docs/book/src/concepts/structured-output-builder.md CONTRIBUTING.md CLAUDE.md
bash scripts/check-markdownlint-config.sh
bash scripts/check-cargo-profile-env-sync.sh
bash scripts/check-cargo-profile-env-sync-selftest.sh
bash scripts/check-release-gaps-selftest.sh
bash scripts/check-breaking-cascade-selftest.sh
bash scripts/check-breaking-cascade.sh
bash scripts/check-native-schema-sync.sh
mdbook build docs/book
```

Expected: every command exits 0. `markdownlint-cli2` prints `Summary: 0 issues in 0 files`, and its `Finding:` line names the six paths. In a `.claude/worktrees` checkout it can lint 0 files without explicit paths, so always pass the paths. The config ignores `docs/superpowers/**`, so the plan, the spec and the probe README are not linted. The doc-coverage script reports at least 80 %.

- [ ] **Step 4: Hand off the PR changes**

Give the coordinator these items. Do not push.

- The mutation table of Step 2 with the failed test names, for the PR body.
- The PR title for #464 (R2.9): `fix(providers): SMA-848 use native structured output on anthropic and close native output schemas on anthropic and bedrock`.
- The note that release-plz bumps both provider crates and the facade. No version is bumped by hand.
