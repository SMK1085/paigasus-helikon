//! The early error of the closed-schema transform and the runaway guard.

use std::cell::Cell;
use std::fmt;

/// The fixed start of every [`UnsupportedSchema`] message. A test pins it.
pub(crate) const ERROR_PREFIX: &str =
    "the output schema has no form that native structured output accepts:";

/// Remedy for `additionalProperties` and `patternProperties`.
pub(super) const REMEDY_MAP: &str = "Use `Vec<Entry>` with a key field.";
/// Remedy for `propertyNames`.
pub(super) const REMEDY_PROPERTY_NAMES: &str = "Use `Vec<Entry>`.";
/// Remedy for `unevaluatedProperties`.
pub(super) const REMEDY_STRUCT: &str = "Use a struct.";
/// Remedy for a complex `const` or `enum` value.
pub(super) const REMEDY_SCALAR_TAG: &str = "Use a scalar tag.";
/// Remedy for a `$ref` that is recursive, not local or does not resolve.
pub(super) const REMEDY_RECURSION: &str = "Use a non-recursive type.";
/// Remedy for a transform thread that cannot start (`thread`).
pub(super) const REMEDY_THREAD: &str =
    "The transform thread could not start. Send the request again later.";
/// Remedy for the runaway guard (`size`).
pub(super) const REMEDY_SIZE: &str = "Make the output type smaller or less deeply nested.";
/// Remedy for `prefixItems`, `items` as an array, `additionalItems` and `unevaluatedItems`.
pub(super) const REMEDY_TUPLE: &str = "Use a struct or `Vec<T>`.";
/// Remedy for `contains`, `minContains`, `maxContains`, the dependency keywords,
/// `minProperties` and `maxProperties`.
pub(super) const REMEDY_CONSTRAINT: &str = "Remove the constraint.";
/// Remedy for `then` and `else` with an object keyword.
pub(super) const REMEDY_CONDITION: &str = "Remove the condition.";
/// Remedy for `schema` on an `Any` node.
pub(super) const REMEDY_ANY: &str = "Use a typed field in place of `serde_json::Value`.";
/// Remedy for `schema` on a `Never` node.
pub(super) const REMEDY_NEVER: &str = "Remove the field.";
/// Remedy for `required` that makes an object node unsatisfiable.
pub(super) const REMEDY_REQUIRED: &str = "Declare the property.";
/// Remedy for `allOf` and `anyOf` that the transform cannot express.
pub(super) const REMEDY_COMPOSITION: &str = "Simplify the composition.";
/// Remedy for `internal`: step 9 found a node outside the subset.
pub(super) const REMEDY_INTERNAL: &str = "Report a bug.";

/// The maximum number of nodes that the transform creates (R2.4, runaway guard).
pub(super) const MAX_CREATED_NODES: usize = 100_000;

/// The maximum depth of the step 0 walk: the nested subschema positions and `$ref` targets on one
/// path, with the root at depth 1. A deeper input gives `size`. The depth counts every `$ref`
/// target again on each path, also a target that the walk finished before, so it bounds the depth
/// of the input with each `$ref` replaced by its target. The node trees of steps 1 to 8 are not
/// deeper than this, plus one.
pub(super) const MAX_DEPTH: usize = 256;

/// The maximum nesting of JSON objects and arrays in the input, with the root at 1. A deeper input
/// gives `size`. Steps 1 to 9 copy, compare and drop `serde_json` values, and these operations
/// recurse. `serde_json::from_str` accepts at most 127 levels, so a parsed input always passes.
pub(super) const MAX_JSON_DEPTH: usize = 128;

/// The stack budget of steps 1 to 8, in bytes. Each recursive function of these steps counts its
/// frame size ([`frame`]) while it runs, and the transform gives `size` at the node of the frame
/// that goes above the budget. The budget is measured against the transform's own thread, not
/// against the thread of the caller: `native_output_schema` runs the transform on a thread with an
/// 8 MiB stack. The budget is also half of a 2 MiB thread stack (the default stack of a spawned
/// thread and of a Tokio worker), and the tests run each deep input at the budget on a 2 MiB
/// thread. When the 8 MiB thread cannot start, the transform does not run: `native_output_schema`
/// returns the error `thread`. Step 0 is not counted here. Its walk depth is bounded separately by
/// [`MAX_DEPTH`], and at that bound it uses about as much stack again. On a 2 MiB thread, about 0.8
/// to 0.9 MiB stays free in each step. That headroom is also for the frames that are not counted
/// and for a compiler that makes larger frames. A frame that is not counted is small, and its depth
/// is bounded by [`MAX_DEPTH`], [`MAX_JSON_DEPTH`] or a counted recursion.
pub(super) const STACK_BUDGET: usize = 1 << 20;

/// The frame size of each recursive function of steps 1 to 8, in bytes. Each value is the largest
/// stack that a debug build uses from the frame of a caller to the frame of the function, measured
/// on aarch64 macOS and rounded up to 256 bytes. A release build uses less. The tests run the
/// worst input of each recursion at the budget on a 2 MiB thread, so a frame that grows too much
/// makes a test fail.
pub(super) mod frame {
    /// `parse` (step 1).
    pub(in super::super) const PARSE: usize = 14_080;
    /// `walk` (steps 3 and 5), with `normalize_form` when `Defs::form` calls it.
    pub(in super::super) const WALK: usize = 4_352;
    /// `children` (steps 3 and 5).
    pub(in super::super) const CHILDREN: usize = 10_752;
    /// `settle` (steps 3 and 5).
    pub(in super::super) const SETTLE: usize = 4_352;
    /// `fold` (step 3).
    pub(in super::super) const FOLD: usize = 3_584;
    /// `distribute` (step 5).
    pub(in super::super) const DISTRIBUTE: usize = 8_960;
    /// `combine`, with `merge` (the merge of step 3).
    pub(in super::super) const COMBINE: usize = 9_984;
    /// `both` (the merge of step 3).
    pub(in super::super) const BOTH: usize = 14_592;
    /// `Defs::form` when it reads a target, with `expand` and the `inline` of the merge.
    pub(in super::super) const FORM: usize = 7_424;
    /// `Finisher::node` (step 2).
    pub(in super::super) const FINISH: usize = 4_096;
    /// `visit` (steps 6 to 8).
    pub(in super::super) const VISIT: usize = 9_472;
}

thread_local! {
    /// The sum of the frame sizes that count against [`STACK_BUDGET`] on this thread.
    static STACK_IN_USE: Cell<usize> = const { Cell::new(0) };
}

/// One recursive frame that counts against [`STACK_BUDGET`] until it is dropped.
#[must_use = "the frame counts only while the value lives"]
pub(super) struct Frame(usize);

impl Frame {
    /// Count a frame of `bytes` for the node at `pointer`. Give `size` at `pointer` when the sum
    /// goes above [`STACK_BUDGET`]; the sum then does not change.
    pub(super) fn enter(bytes: usize, pointer: &str) -> Result<Frame, UnsupportedSchema> {
        STACK_IN_USE.with(|used| {
            let next = used.get() + bytes;
            if next > STACK_BUDGET {
                return Err(UnsupportedSchema::new("size", pointer, REMEDY_SIZE));
            }
            used.set(next);
            Ok(Frame(bytes))
        })
    }

    /// The sum of the frame sizes that count now on this thread.
    #[cfg(test)]
    pub(super) fn in_use() -> usize {
        STACK_IN_USE.with(Cell::get)
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        STACK_IN_USE.with(|used| used.set(used.get() - self.0));
    }
}

/// A schema that native structured output cannot accept (R2.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnsupportedSchema {
    /// The input keyword, for example `additionalProperties`.
    pub(crate) keyword: &'static str,
    /// An RFC 6901 pointer into the input. The root is written as `#`.
    pub(crate) pointer: String,
    /// The fixed remedy text.
    pub(crate) remedy: &'static str,
}

impl UnsupportedSchema {
    /// Make an error. The empty pointer (the root) becomes `#`.
    pub(super) fn new(keyword: &'static str, pointer: &str, remedy: &'static str) -> Self {
        let pointer = if pointer.is_empty() { "#" } else { pointer };
        Self {
            keyword,
            pointer: pointer.to_owned(),
            remedy,
        }
    }
}

impl fmt::Display for UnsupportedSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            keyword,
            pointer,
            remedy,
        } = self;
        write!(f, "{ERROR_PREFIX} `{keyword}` at {pointer}. {remedy}")
    }
}

impl std::error::Error for UnsupportedSchema {}

/// The counter of created nodes for steps 2, 3 and 5.
pub(super) struct Budget {
    created: usize,
}

impl Budget {
    /// Start a counter at zero.
    pub(super) fn new() -> Self {
        Self { created: 0 }
    }

    /// Count `n` more created nodes. Give the error `size` (pointer `#`) as soon as the count
    /// goes above [`MAX_CREATED_NODES`].
    pub(super) fn add(&mut self, n: usize) -> Result<(), UnsupportedSchema> {
        self.created = self.created.saturating_add(n);
        if self.created > MAX_CREATED_NODES {
            return Err(UnsupportedSchema::new("size", "", REMEDY_SIZE));
        }
        Ok(())
    }

    /// The number of nodes that can still be created before the guard stops.
    pub(super) fn remaining(&self) -> usize {
        MAX_CREATED_NODES.saturating_sub(self.created)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_starts_with_the_fixed_prefix() {
        let e = UnsupportedSchema {
            keyword: "additionalProperties",
            pointer: "/properties/m".into(),
            remedy: REMEDY_MAP,
        };
        assert_eq!(
            e.to_string(),
            "the output schema has no form that native structured output accepts: `additionalProperties` at /properties/m. Use `Vec<Entry>` with a key field."
        );
    }

    #[test]
    fn budget_errors_above_100_000() {
        let mut b = Budget::new();
        assert!(b.add(100_000).is_ok());
        let e = b.add(1).unwrap_err();
        assert_eq!((e.keyword, e.pointer.as_str()), ("size", "#"));
    }

    #[test]
    fn remedy_texts_are_fixed() {
        assert_eq!(MAX_CREATED_NODES, 100_000);
        for (got, want) in [
            (REMEDY_MAP, "Use `Vec<Entry>` with a key field."),
            (REMEDY_PROPERTY_NAMES, "Use `Vec<Entry>`."),
            (REMEDY_STRUCT, "Use a struct."),
            (REMEDY_SCALAR_TAG, "Use a scalar tag."),
            (REMEDY_RECURSION, "Use a non-recursive type."),
            (
                REMEDY_SIZE,
                "Make the output type smaller or less deeply nested.",
            ),
            (REMEDY_TUPLE, "Use a struct or `Vec<T>`."),
            (REMEDY_CONSTRAINT, "Remove the constraint."),
            (REMEDY_CONDITION, "Remove the condition."),
            (
                REMEDY_ANY,
                "Use a typed field in place of `serde_json::Value`.",
            ),
            (REMEDY_NEVER, "Remove the field."),
            (REMEDY_REQUIRED, "Declare the property."),
            (REMEDY_COMPOSITION, "Simplify the composition."),
            (REMEDY_INTERNAL, "Report a bug."),
        ] {
            assert_eq!(got, want);
        }
    }

    #[test]
    fn root_pointer_is_written_as_hash() {
        assert_eq!(
            UnsupportedSchema::new("enum", "", REMEDY_SCALAR_TAG).pointer,
            "#"
        );
        assert_eq!(
            UnsupportedSchema::new("enum", "/a", REMEDY_SCALAR_TAG).pointer,
            "/a"
        );
    }

    #[test]
    fn implements_std_error() {
        let e: Box<dyn std::error::Error> =
            Box::new(UnsupportedSchema::new("size", "", REMEDY_SIZE));
        assert!(e.to_string().starts_with(ERROR_PREFIX));
    }

    #[test]
    fn frames_count_against_the_stack_budget_until_dropped() {
        assert_eq!(Frame::in_use(), 0);
        let half = Frame::enter(STACK_BUDGET / 2, "/a").unwrap();
        let rest = Frame::enter(STACK_BUDGET - STACK_BUDGET / 2, "/b").unwrap();
        assert_eq!(Frame::in_use(), STACK_BUDGET);
        let e = Frame::enter(1, "/c").err().unwrap();
        assert_eq!(
            (e.keyword, e.pointer.as_str(), e.remedy),
            ("size", "/c", REMEDY_SIZE)
        );
        assert_eq!(Frame::in_use(), STACK_BUDGET);
        drop(rest);
        assert!(Frame::enter(1, "/c").is_ok());
        drop(half);
        assert_eq!(Frame::in_use(), 0);
    }
}
