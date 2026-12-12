//! Step 2 of the closed-schema transform (R2.4 step 2): keep or inline each `$ref`.
//!
//! [`Defs`] caches the pre-close form of each `$ref` target: the result of steps 1 to 5
//! (`parse`, then `normalize`). Steps 6
//! to 8 never run on a cached form, because a closed target would forbid the properties of the
//! other side of a merge. [`finish`] runs after step 5 and decides each `$ref` that is left:
//!
//! - Under an object root, a plain `$ref` to a whole root entry (`/$defs/<name>` or
//!   `/definitions/<name>`) stays when it is a property value, an `items` schema or an `anyOf`
//!   branch. The kept entry is finished in the same way (transitively).
//! - Every other `$ref` is inlined: an `allOf` member (also the member of a ref composition), a
//!   pointer that is not a whole root entry, and every `$ref` under a root that is not an object.
//! - A `$ref` whose target form is `Any` or `Never` becomes that form. It is never kept.
//!
//! The kept entries use one keyword: `$defs` when the input root has a `$defs` object, else
//! `definitions`. A whole-entry `$ref` into the other keyword is inlined. The output root holds
//! only the kept entries; no other node holds `$defs` or `definitions`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::distribute::normalize_form;
use super::error::{frame, Budget, Frame, UnsupportedSchema, REMEDY_RECURSION};
use super::input::{escape, resolve, unescape};
use super::node::{parse, JsonType, Mark, Node, Properties, Ref};
use super::pipeline::Report;

/// The cache of `$ref` targets in their pre-close form.
pub(super) struct Defs<'a> {
    /// The input root. Every `$ref` resolves against it.
    root: &'a Value,
    /// The input declares draft 07 or older.
    draft07: bool,
    /// The pre-close form of each target, keyed by the normalized pointer.
    cache: BTreeMap<String, Node>,
    /// The number of targets that were read into the cache.
    expansions: usize,
    /// The targets that are being read, for the recursion defense.
    reading: BTreeSet<String>,
    /// The removed branches of the cached forms (step 5). Each target is read one time, so each
    /// pointer is here one time.
    report: Report,
}

impl<'a> Defs<'a> {
    /// Make an empty cache for the input `root`.
    pub(super) fn new(root: &'a Value, draft07: bool) -> Self {
        Self {
            root,
            draft07,
            cache: BTreeMap::new(),
            expansions: 0,
            reading: BTreeSet::new(),
            report: Report::default(),
        }
    }

    /// The cached pre-close form of the target `target`. Read it on first use. The merges of
    /// the form count against the runaway guard.
    fn form(&mut self, target: &str, budget: &mut Budget) -> Result<&Node, UnsupportedSchema> {
        if !self.cache.contains_key(target) {
            let _frame = Frame::enter(frame::FORM, target)?;
            // Step 0 rejects a recursive ref and a ref that does not resolve; these are defenses.
            if !self.reading.insert(target.to_owned()) {
                return Err(UnsupportedSchema::new("$ref", target, REMEDY_RECURSION));
            }
            let root = self.root;
            let v = resolve(root, target)
                .ok_or_else(|| UnsupportedSchema::new("$ref", target, REMEDY_RECURSION))?;
            // Steps 1 to 5.
            let n = parse(root, v, target, self.draft07)?;
            let mut report = Report::default();
            let n = normalize_form(n, self, budget, &mut report)?;
            self.report.removed_branches.extend(report.removed_branches);
            self.reading.remove(target);
            self.cache.insert(target.to_owned(), n);
            self.expansions += 1;
        }
        Ok(&self.cache[target])
    }

    /// A copy of the pre-close form of the target of `r`. The copy counts against the runaway
    /// guard.
    pub(super) fn expand(
        &mut self,
        r: &Ref,
        budget: &mut Budget,
    ) -> Result<Node, UnsupportedSchema> {
        let n = self.form(&r.target, budget)?.clone();
        budget.add(n.count())?;
        Ok(n)
    }

    /// Take the removed branches of the cached forms.
    pub(super) fn take_report(&mut self) -> Report {
        std::mem::take(&mut self.report)
    }

    /// The number of targets that were read into the cache.
    #[cfg(test)]
    pub(super) fn expansions(&self) -> usize {
        self.expansions
    }
}

/// The root entries that kept `$ref`s reach.
#[derive(Debug)]
pub(super) struct Kept {
    /// `"$defs"` or `"definitions"`.
    pub(super) keyword: &'static str,
    /// The entries, keyed by the decoded name, each already finished (its own `$ref`s are kept
    /// or inlined).
    pub(super) entries: BTreeMap<String, Node>,
}

/// Step 2: keep or inline each `$ref` that is left in `root` after step 5.
///
/// # Errors
///
/// Gives `$ref` for a recursive or unresolved `$ref` (step 0 rejects both first), and `size` when
/// the runaway guard stops.
pub(super) fn finish(
    root: Node,
    defs: &mut Defs<'_>,
    budget: &mut Budget,
) -> Result<(Node, Kept), UnsupportedSchema> {
    let keyword = if defs.root.get("$defs").is_some_and(Value::is_object) {
        "$defs"
    } else {
        "definitions"
    };
    let mut f = Finisher {
        defs,
        budget,
        keep: None,
        wanted: BTreeSet::new(),
        queue: Vec::new(),
        stack: Vec::new(),
    };
    // A root that is a plain `$ref` is its target.
    let mut root = root;
    while let Some(r) = root.reference.clone() {
        f.push(&r, &root.origin)?;
        root = f.defs.expand(&r, f.budget)?;
    }
    if is_object_root(&root) {
        f.keep = Some(keyword);
    }
    f.node(&mut root, false)?;
    f.stack.clear();

    let mut entries = BTreeMap::new();
    while let Some(name) = f.queue.pop() {
        let r = Ref {
            raw: String::new(),
            target: format!("/{keyword}/{}", escape(&name)),
        };
        let mut entry = f.defs.expand(&r, f.budget)?;
        f.stack.push(r.target);
        // The top of an entry is not a keep position: an alias entry is inlined.
        f.node(&mut entry, false)?;
        f.stack.clear();
        entries.insert(name, entry);
    }
    Ok((root, Kept { keyword, entries }))
}

/// Return `true` for an object root: the mark is `Schema`, it has no `anyOf` source, and its type
/// set is `{object}`, or it has no `type` and has an object keyword.
fn is_object_root(n: &Node) -> bool {
    if n.mark != Mark::Schema || !n.any_of.is_empty() {
        return false;
    }
    match &n.types {
        Some(t) => t.0.len() == 1 && t.contains(JsonType::Object),
        None => n.properties.is_some() || n.required.is_some() || n.closed || n.unevaluated_closed,
    }
}

/// The walk of [`finish`].
struct Finisher<'d, 'a> {
    defs: &'d mut Defs<'a>,
    budget: &'d mut Budget,
    /// The entry keyword under an object root; `None` inlines every `$ref`.
    keep: Option<&'static str>,
    /// The names of the kept entries.
    wanted: BTreeSet<String>,
    /// The kept entries that are not finished yet.
    queue: Vec<String>,
    /// The targets that are being inlined, for the recursion defense.
    stack: Vec<String>,
}

impl Finisher<'_, '_> {
    /// Record that the target of `r` is inlined at `origin`. A target that is already being
    /// inlined is a recursive type: step 0 rejects it first; this is a defense.
    fn push(&mut self, r: &Ref, origin: &str) -> Result<(), UnsupportedSchema> {
        if self.stack.contains(&r.target) {
            return Err(UnsupportedSchema::new("$ref", origin, REMEDY_RECURSION));
        }
        self.stack.push(r.target.clone());
        Ok(())
    }

    /// The decoded name of a whole root entry that `r` points to, under an object root.
    fn entry_name(&self, r: &Ref) -> Option<String> {
        let rest = r.target.strip_prefix(&format!("/{}/", self.keep?))?;
        if rest.contains('/') {
            return None;
        }
        unescape(rest)
    }

    /// The mark of the target of `r`. An entry that is itself a plain `$ref` (an alias) has the
    /// mark of the end of its chain. A cycle of aliases reads as `Schema`; inlining then gives
    /// the error.
    fn mark_through_aliases(&mut self, r: &Ref) -> Result<Mark, UnsupportedSchema> {
        let mut seen = BTreeSet::new();
        let mut target = r.target.clone();
        loop {
            let form = self.defs.form(&target, self.budget)?;
            match &form.reference {
                Some(next) if seen.insert(target.clone()) => target = next.target.clone(),
                Some(_) => return Ok(Mark::Schema),
                None => return Ok(form.mark),
            }
        }
    }

    /// Finish the node `n`. `keepable` is `true` at a property value, an `items` schema and an
    /// `anyOf` branch.
    ///
    /// A chain of aliases (a target that is a plain `$ref` again) is inlined in a loop, one target
    /// after the other, not by recursion. Step 0 bounds the length of the chain, but a recursion
    /// for each alias would use the stack budget.
    fn node(&mut self, n: &mut Node, keepable: bool) -> Result<(), UnsupportedSchema> {
        let _frame = Frame::enter(frame::FINISH, &n.origin)?;
        // The targets that this call inlines stay on the stack until its subtree is finished.
        let depth = self.stack.len();
        while let Some(r) = n.reference.clone() {
            if keepable {
                if let Some(name) = self.entry_name(&r) {
                    if self.mark_through_aliases(&r)? == Mark::Schema {
                        if self.wanted.insert(name.clone()) {
                            self.queue.push(name);
                        }
                        self.stack.truncate(depth);
                        return Ok(());
                    }
                }
            }
            self.push(&r, &n.origin)?;
            *n = self.defs.expand(&r, self.budget)?;
        }
        for p in n.properties.iter_mut().flat_map(Properties::values_mut) {
            self.node(p, true)?;
        }
        if let Some(items) = n.items.as_deref_mut() {
            self.node(items, true)?;
        }
        for m in &mut n.all_of {
            self.node(m, false)?;
        }
        for b in n.any_of.iter_mut().flat_map(|s| &mut s.branches) {
            self.node(b, true)?;
        }
        self.stack.truncate(depth);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::native_schema::error::Budget;
    use crate::translate::native_schema::node::{parse, Mark, Ref};
    use crate::translate::native_schema::pipeline::upto;
    use serde_json::{json, Value};

    fn out(s: Value) -> Value {
        upto(&s, 2).unwrap().0
    }
    fn money() -> Value {
        json!({"type":"object","properties":{"x":{"type":"string"}}})
    }

    #[test]
    fn plain_ref_in_property_items_and_branch_is_kept() {
        let s = json!({"type":"object","properties":{
            "a":{"$ref":"#/$defs/M"},
            "b":{"type":"array","items":{"$ref":"#/$defs/M"}},
            "c":{"anyOf":[{"$ref":"#/$defs/M"},{"type":"null"}]}},"$defs":{"M":money()}});
        let v = out(s.clone());
        assert_eq!(v["properties"]["a"], json!({"$ref":"#/$defs/M"}));
        assert_eq!(v["properties"]["b"]["items"], json!({"$ref":"#/$defs/M"}));
        assert_eq!(
            v["properties"]["c"]["anyOf"][0],
            json!({"$ref":"#/$defs/M"})
        );
        assert_eq!(
            v["$defs"].as_object().unwrap().keys().collect::<Vec<_>>(),
            ["M"]
        );
        let root = &s;
        let mut d = Defs::new(root, false);
        let mut b = Budget::new();
        let _ = finish(parse(root, root, "#", false).unwrap(), &mut d, &mut b).unwrap();
        assert_eq!(d.expansions(), 1);
    }
    #[test]
    fn nested_pointer_ref_is_inlined() {
        let v = out(
            json!({"type":"object","properties":{"a":{"$ref":"#/$defs/M/properties/x"}},"$defs":{"M":money()}}),
        );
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
        let v = out(
            json!({"type":"object","properties":{"a":{"$ref":"#/$defs/M"}},"$defs":{
            "M":{"type":"object","properties":{"n":{"$ref":"#/$defs/N"}}},
            "N":{"type":"string"},"O":{"type":"integer"}}}),
        );
        assert_eq!(
            v["$defs"].as_object().unwrap().keys().collect::<Vec<_>>(),
            ["M", "N"]
        );
    }
    #[test]
    fn non_root_defs_are_removed() {
        let v = out(
            json!({"type":"object","properties":{"a":{"type":"object","$defs":{"X":{"type":"string"}},"properties":{}}}}),
        );
        assert!(v["properties"]["a"].get("$defs").is_none());
    }
    #[test]
    fn percent_encoded_and_tilde_names_are_kept_with_the_raw_ref() {
        let v = out(
            json!({"type":"object","properties":{"a":{"$ref":"#/$defs/a~1b"},"b":{"$ref":"#/$defs/My%20Type"}},
            "$defs":{"a/b":{"type":"string"},"My Type":{"type":"integer"}}}),
        );
        assert_eq!(v["properties"]["a"], json!({"$ref":"#/$defs/a~1b"}));
        assert_eq!(v["properties"]["b"], json!({"$ref":"#/$defs/My%20Type"}));
        assert_eq!(v["$defs"]["a/b"], json!({"type":"string"}));
        assert_eq!(v["$defs"]["My Type"], json!({"type":"integer"}));
    }
    #[test]
    fn definitions_keyword_stays_definitions() {
        let v = out(
            json!({"type":"object","properties":{"a":{"$ref":"#/definitions/M"}},"definitions":{"M":money()}}),
        );
        assert_eq!(v["definitions"]["M"], money());
    }
    #[test]
    fn draft07_ref_with_siblings_is_kept_as_plain_ref() {
        let v = out(
            json!({"$schema":"http://json-schema.org/draft-07/schema#","type":"object",
            "properties":{"a":{"$ref":"#/definitions/M","description":"ignored"}},"definitions":{"M":money()}}),
        );
        assert_eq!(v["properties"]["a"], json!({"$ref":"#/definitions/M"}));
    }
    #[test]
    fn ref_to_any_entry_becomes_any() {
        let s = json!({"type":"object","properties":{"a":{"$ref":"#/$defs/V"}},"$defs":{"V":{"description":"value"}}});
        let mut d = Defs::new(&s, false);
        let mut b = Budget::new();
        let r = Ref {
            raw: "#/$defs/V".into(),
            target: "/$defs/V".into(),
        };
        assert_eq!(d.expand(&r, &mut b).unwrap().mark, Mark::Any);
    }

    // Tests added beyond the brief.

    #[test]
    fn any_and_never_entries_replace_the_ref_and_are_not_kept() {
        let v = out(json!({"type":"object","properties":{
            "a":{"$ref":"#/$defs/V"},"b":{"$ref":"#/$defs/F"}},
            "$defs":{"V":{"description":"value"},"F":false}}));
        assert_eq!(v["properties"]["a"], json!({"description":"value"}));
        assert_eq!(v["properties"]["b"], json!(false));
        assert!(v.get("$defs").is_none());
    }
    #[test]
    fn ref_composition_and_all_of_ref_are_inlined_and_the_entry_is_removed() {
        let v = out(json!({"type":"object","properties":{
            "a":{"$ref":"#/$defs/M","description":"field"},
            "b":{"allOf":[{"$ref":"#/$defs/M"}]}},"$defs":{"M":money()}}));
        // `upto(s, 2)` merges `allOf` (Task 6), so the inlined target is merged into the node.
        assert_eq!(
            v["properties"]["a"],
            json!({"description":"field","type":"object","properties":{"x":{"type":"string"}}})
        );
        assert_eq!(v["properties"]["b"], money());
        assert!(v.get("$defs").is_none());
    }
    #[test]
    fn root_plain_ref_is_inlined_then_the_root_keeps_its_refs() {
        let v = out(json!({"$ref":"#/$defs/R","$defs":{
            "R":{"type":"object","properties":{"m":{"$ref":"#/$defs/M"}}},"M":money()}}));
        assert_eq!(v["type"], json!("object"));
        assert_eq!(v["properties"]["m"], json!({"$ref":"#/$defs/M"}));
        assert_eq!(
            v["$defs"].as_object().unwrap().keys().collect::<Vec<_>>(),
            ["M"]
        );
    }
    #[test]
    fn nested_refs_inside_an_inlined_target_are_finished() {
        let v = out(
            json!({"anyOf":[{"$ref":"#/$defs/M"},{"type":"null"}],"$defs":{
            "M":{"type":"object","properties":{"n":{"$ref":"#/$defs/N"}}},"N":{"type":"string"}}}),
        );
        assert_eq!(v["anyOf"][0]["properties"]["n"], json!({"type":"string"}));
    }
    #[test]
    fn entry_alias_is_resolved_to_the_aliased_entry() {
        let v = out(
            json!({"type":"object","properties":{"a":{"$ref":"#/$defs/A"}},"$defs":{
            "A":{"$ref":"#/$defs/M"},"M":money()}}),
        );
        assert_eq!(v["properties"]["a"], json!({"$ref":"#/$defs/A"}));
        assert_eq!(v["$defs"]["A"], money());
    }
    #[test]
    fn alias_of_an_any_entry_becomes_any() {
        let v = out(
            json!({"type":"object","properties":{"a":{"$ref":"#/$defs/A"}},"$defs":{
            "A":{"$ref":"#/$defs/V"},"V":{"description":"value"}}}),
        );
        assert_eq!(v["properties"]["a"], json!({"description":"value"}));
        assert!(v.get("$defs").is_none());
    }
    #[test]
    fn expand_counts_the_clone_against_the_budget() {
        let s =
            json!({"type":"object","properties":{"a":{"$ref":"#/$defs/M"}},"$defs":{"M":money()}});
        let mut d = Defs::new(&s, false);
        let mut b = Budget::new();
        let r = Ref {
            raw: "#/$defs/M".into(),
            target: "/$defs/M".into(),
        };
        b.add(99_999).unwrap();
        // `money()` is two nodes: 99 999 + 2 goes above the guard.
        let e = d.expand(&r, &mut b).unwrap_err();
        assert_eq!((e.keyword, e.pointer.as_str()), ("size", "#"));
    }
    #[test]
    fn a_recursive_ref_gives_the_ref_error_without_step_0() {
        let s = json!({"anyOf":[{"$ref":"#/$defs/L"},{"type":"null"}],"$defs":{
            "L":{"type":"object","properties":{"next":{"$ref":"#/$defs/L"}}}}});
        let mut d = Defs::new(&s, false);
        let mut b = Budget::new();
        let e = finish(parse(&s, &s, "#", false).unwrap(), &mut d, &mut b).unwrap_err();
        assert_eq!(e.keyword, "$ref");
    }
    #[test]
    fn mixed_keywords_keep_one_and_inline_the_other() {
        let v = out(json!({"type":"object","properties":{
            "a":{"$ref":"#/$defs/M"},"b":{"$ref":"#/definitions/N"}},
            "$defs":{"M":money()},"definitions":{"N":{"type":"string"}}}));
        assert_eq!(v["properties"]["a"], json!({"$ref":"#/$defs/M"}));
        assert_eq!(v["properties"]["b"], json!({"type":"string"}));
        assert!(v.get("definitions").is_none());
    }
}
