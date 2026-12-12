//! The early error of the closed-schema transform and the runaway guard.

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
/// Remedy for the runaway guard (`size`).
pub(super) const REMEDY_SIZE: &str = "Make the output type smaller.";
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
/// path, with the root at depth 1. A deeper input gives `size`. The steps recurse on the input, so
/// without this bound a long `$ref` chain overflows the stack before the runaway guard starts.
pub(super) const MAX_DEPTH: usize = 256;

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
            (REMEDY_SIZE, "Make the output type smaller."),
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
}
