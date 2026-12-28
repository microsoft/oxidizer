// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::slice;

use crate::{FieldValue, validate};

// Concrete state gives IntoIterator a nameable type without boxing a closure-based iterator.
pub(super) struct CorsTokens<'a> {
    values: slice::Iter<'a, FieldValue>,
    remaining: &'a [u8],
}

impl<'a> CorsTokens<'a> {
    pub(super) const fn new(values: slice::Iter<'a, FieldValue>) -> Self {
        Self { values, remaining: &[] }
    }
}

impl<'a> Iterator for CorsTokens<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if
            // #[gamma::skip(cond.always_false, cond.negate, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            self.remaining.is_empty() {
                // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                self.remaining = self.values.next()?.as_bytes();
            }
            let end = self.remaining.iter().position(|byte| *byte == b',').unwrap_or(self.remaining.len());
            let (item, rest) = self.remaining.split_at(end);
            self.remaining = rest
                .get(
                    // #[gamma::skip(literal.int_decrement, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                    1..,
                )
                .unwrap_or_default();
            let item = validate::trim_ows(item);
            if !item.is_empty() {
                return Some(item);
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        // `next` skips empty members. On each line, every yielded token needs a byte
        // and adjacent tokens need a comma, so ceil(line_len / 2) is an upper bound.
        // Round each line separately: a new header line needs no separator.
        let upper = self
            .values
            .as_slice()
            .iter()
            .try_fold(self.remaining.len().div_ceil(2), |acc, value| {
                acc.checked_add(value.as_bytes().len().div_ceil(2))
            });
        (0, upper)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use crate::FieldValue;
    use crate::headers::{AccessControlAllowHeadersOwned, AccessControlAllowMethodsOwned};

    fn assert_size_hint_sound<I: Iterator>(mut iter: I) -> Vec<I::Item> {
        let mut items = Vec::new();
        let mut hints = Vec::new();
        loop {
            hints.push(iter.size_hint());
            let Some(item) = iter.next() else {
                break;
            };
            items.push(item);
        }
        let total = items.len();
        for (yielded, (lower, upper)) in hints.into_iter().enumerate() {
            let remaining = total - yielded;
            assert!(lower <= remaining, "lower bound {lower} exceeded remaining {remaining}");
            if let Some(upper) = upper {
                assert!(
                    upper >= remaining,
                    "upper bound {upper} was below remaining {remaining} after yielding {yielded} items"
                );
                assert!(lower <= upper, "lower bound {lower} exceeded upper bound {upper}");
            }
        }
        items
    }

    #[test]
    fn size_hint_remains_sound_across_partially_consumed_multiline_values() {
        let methods =
            AccessControlAllowMethodsOwned::from_field_values([FieldValue::from_static("A,B"), FieldValue::from_static("C,D")]).unwrap();
        let yielded_methods: Vec<_> = assert_size_hint_sound(methods.methods())
            .into_iter()
            .map(|method| method.as_str().to_owned())
            .collect();
        assert_eq!(yielded_methods, ["A", "B", "C", "D"]);

        let headers =
            AccessControlAllowHeadersOwned::from_field_values([FieldValue::from_static("x-a,x-b"), FieldValue::from_static("x-c,x-d")])
                .unwrap();
        let yielded_headers: Vec<_> = assert_size_hint_sound(headers.header_names())
            .into_iter()
            .map(|name| name.as_str().to_owned())
            .collect();
        assert_eq!(yielded_headers, ["x-a", "x-b", "x-c", "x-d"]);
    }
}
