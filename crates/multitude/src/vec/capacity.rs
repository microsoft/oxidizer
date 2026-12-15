// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Computes the target capacity for amortized vector growth.
///
/// The shared vector families use this policy unless a documented ownership
/// difference requires another rule. The small startup floor makes initial
/// growth useful, and doubling limits repeated relocations as a vector grows.
pub(super) fn grow_target(cur: usize, needed: usize) -> usize {
    // #[gamma::skip(literal.int_to_one, literal.int_to_zero, reason = "Changing either growth-policy constant still returns enough capacity but changes only the allocation-count performance tradeoff, which the API does not constrain")]
    needed.max(4).max(cur.saturating_mul(2))
}

/// Reports whether an extension needs capacity beyond the remaining slots.
pub(super) const fn extend_needs_growth(remaining: usize, additional: usize) -> bool {
    remaining < additional
}
