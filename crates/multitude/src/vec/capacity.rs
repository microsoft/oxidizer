// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Computes the target capacity for amortized vector growth.
///
/// Both vector families use this common policy. Its startup floor avoids
/// immediately repeated growth, while doubling limits repeated relocations.
/// Saturation preserves the arithmetic path; allocation code rejects requests
/// whose layout cannot be represented.
pub(super) fn grow_target(cur: usize, needed: usize) -> usize {
    // #[gamma::skip(literal.int_to_one, literal.int_to_zero, reason = "Changing either growth-policy constant still returns enough capacity but changes only the allocation-count performance tradeoff, which the API does not constrain")]
    needed.max(4).max(cur.saturating_mul(2))
}

/// Reports whether an extension needs capacity beyond the remaining slots.
pub(super) const fn extend_needs_growth(remaining: usize, additional: usize) -> bool {
    remaining < additional
}
