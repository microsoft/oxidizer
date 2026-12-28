// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::fmt;

use super::{Encoder, Error};

/// Runtime contract implemented by `ToQuery` derive output.
#[doc(hidden)]
pub trait EncodeFields {
    /// Compile-time parameter schema used to detect flattened ambiguity once.
    const SCHEMA: &'static QuerySchema;

    /// First ambiguous canonical parameter in this schema, computed at compile time.
    const AMBIGUOUS_PARAMETER: Option<&'static str> = Self::SCHEMA.first_ambiguous_parameter();

    /// Writes the fields of this schema to an encoder.
    fn encode_fields<W: fmt::Write>(&self, encoder: &mut Encoder<'_, W>) -> Result<(), Error>;
}

/// Compile-time parameter metadata for a derived `ToQuery` schema.
#[doc(hidden)]
pub struct QuerySchema {
    /// Canonical parameter names emitted by direct fields of this struct.
    pub direct_canonical: &'static [&'static str],
    /// All parameter names (canonical and aliases) claimed by direct fields.
    pub direct_claims: &'static [&'static str],
    /// Schemas of `#[query(flatten)]` child fields.
    pub flattened: &'static [&'static Self],
}

impl QuerySchema {
    /// Returns the first canonical parameter name that collides with another
    /// direct or flattened claim in this schema, if any.
    #[must_use]
    pub const fn first_ambiguous_parameter(&self) -> Option<&'static str> {
        let mut i = 0;
        while i < self.direct_canonical.len() {
            let name = self.direct_canonical[i];
            if self.any_flattened_claims(name, None) {
                return Some(name);
            }
            i += 1;
        }

        let mut j = 0;
        while j < self.flattened.len() {
            let child = self.flattened[j];
            if let Some(name) = child.first_ambiguous_parameter() {
                return Some(name);
            }
            if let Some(name) = self.first_collision_in_child(child, j) {
                return Some(name);
            }
            j += 1;
        }

        None
    }

    const fn claims(&self, name: &str) -> bool {
        if slice_contains(self.direct_claims, name) {
            return true;
        }
        self.any_flattened_claims(name, None)
    }

    const fn any_flattened_claims(&self, name: &str, skip_index: Option<usize>) -> bool {
        let mut i = 0;
        while i < self.flattened.len() {
            let skipped = match skip_index {
                Some(skip) => i == skip,
                None => false,
            };
            if !skipped && self.flattened[i].claims(name) {
                return true;
            }
            i += 1;
        }
        false
    }

    const fn first_collision_in_child(&self, child: &Self, child_index: usize) -> Option<&'static str> {
        let mut i = 0;
        while i < child.direct_canonical.len() {
            let name = child.direct_canonical[i];
            if slice_contains(self.direct_claims, name) || self.any_flattened_claims(name, Some(child_index)) {
                return Some(name);
            }
            i += 1;
        }

        let mut j = 0;
        while j < child.flattened.len() {
            if let Some(name) = self.first_collision_in_child(child.flattened[j], child_index) {
                return Some(name);
            }
            j += 1;
        }

        None
    }
}

impl fmt::Debug for QuerySchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuerySchema")
            .field("direct_canonical", &self.direct_canonical.len())
            .field("direct_claims", &self.direct_claims.len())
            .field("flattened", &self.flattened.len())
            .finish()
    }
}

const fn slice_contains(haystack: &[&str], needle: &str) -> bool {
    let mut i = 0;
    while i < haystack.len() {
        if str_eq(haystack[i], needle) {
            return true;
        }
        i += 1;
    }
    false
}

const fn str_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut i = 0;
    while i < left.len() {
        if left[i] != right[i] {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAF_A: QuerySchema = QuerySchema {
        direct_canonical: &["alpha"],
        direct_claims: &["alpha", "a_alias"],
        flattened: &[],
    };
    const LEAF_B: QuerySchema = QuerySchema {
        direct_canonical: &["beta"],
        direct_claims: &["beta", "b_alias"],
        flattened: &[],
    };
    const LEAF_A_DUP: QuerySchema = QuerySchema {
        direct_canonical: &["alpha"],
        direct_claims: &["alpha"],
        flattened: &[],
    };
    const LEAF_COLLIDES_WITH_B_ALIAS: QuerySchema = QuerySchema {
        direct_canonical: &["b_alias"],
        direct_claims: &["b_alias"],
        flattened: &[],
    };

    const NESTED_INNER: QuerySchema = QuerySchema {
        direct_canonical: &["mid"],
        direct_claims: &["mid"],
        flattened: &[&LEAF_A],
    };
    const BROKEN_CHILD: QuerySchema = QuerySchema {
        direct_canonical: &[],
        direct_claims: &[],
        flattened: &[&LEAF_A, &LEAF_A_DUP],
    };

    #[test]
    fn valid_direct_and_flattened_schemas_have_no_ambiguity() {
        let no_flatten = QuerySchema {
            direct_canonical: &["ab", "abc"],
            direct_claims: &["ab", "abc"],
            flattened: &[],
        };
        assert_eq!(no_flatten.first_ambiguous_parameter(), None);

        let distinct_siblings = QuerySchema {
            direct_canonical: &["root"],
            direct_claims: &["root", "r"],
            flattened: &[&LEAF_A, &LEAF_B],
        };
        assert_eq!(distinct_siblings.first_ambiguous_parameter(), None);
    }

    #[test]
    fn parent_and_child_alias_collisions_are_detected() {
        let direct_hits_child_alias = QuerySchema {
            direct_canonical: &["a_alias"],
            direct_claims: &["a_alias"],
            flattened: &[&LEAF_A],
        };
        assert_eq!(direct_hits_child_alias.first_ambiguous_parameter(), Some("a_alias"));

        let child_hits_outer_alias = QuerySchema {
            direct_canonical: &["root"],
            direct_claims: &["root", "alpha"],
            flattened: &[&LEAF_A],
        };
        assert_eq!(child_hits_outer_alias.first_ambiguous_parameter(), Some("alpha"));
    }

    #[test]
    fn sibling_flattened_alias_collision_is_detected() {
        let sibling_collision = QuerySchema {
            direct_canonical: &[],
            direct_claims: &[],
            flattened: &[&LEAF_B, &LEAF_COLLIDES_WITH_B_ALIAS],
        };
        assert_eq!(sibling_collision.first_ambiguous_parameter(), Some("b_alias"));
    }

    #[test]
    fn nested_valid_schema_has_no_ambiguity() {
        let nested_valid = QuerySchema {
            direct_canonical: &["top"],
            direct_claims: &["top"],
            flattened: &[&NESTED_INNER, &LEAF_B],
        };
        assert_eq!(nested_valid.first_ambiguous_parameter(), None);
    }

    #[test]
    fn recursive_nested_collisions_are_detected() {
        let nested_outer_collision = QuerySchema {
            direct_canonical: &["top"],
            direct_claims: &["top"],
            flattened: &[&NESTED_INNER, &LEAF_A_DUP],
        };
        assert_eq!(nested_outer_collision.first_ambiguous_parameter(), Some("alpha"));

        let wrapper_around_broken = QuerySchema {
            direct_canonical: &["top"],
            direct_claims: &["top"],
            flattened: &[&BROKEN_CHILD],
        };
        assert_eq!(wrapper_around_broken.first_ambiguous_parameter(), Some("alpha"));
    }

    #[test]
    fn debug_summarizes_schema_counts_without_dumping_names() {
        assert_eq!(
            alloc::format!("{LEAF_A:?}"),
            "QuerySchema { direct_canonical: 1, direct_claims: 2, flattened: 0 }"
        );
        assert_eq!(
            alloc::format!("{NESTED_INNER:?}"),
            "QuerySchema { direct_canonical: 1, direct_claims: 1, flattened: 1 }"
        );
    }

    #[test]
    fn str_eq_handles_length_and_byte_differences() {
        assert!(str_eq("alpha", "alpha"));
        assert!(!str_eq("alpha", "alph"));
        assert!(!str_eq("alph", "alpha"));
        assert!(!str_eq("alpha", "alphb"));
    }
}
