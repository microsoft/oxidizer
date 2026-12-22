// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Resource limits applied while parsing or producing a query string.
///
/// All length limits are measured in bytes. Pair and repeated-value limits
/// count non-empty query pairs: every element accepted into a repeated field is
/// also counted against `max_pairs`, so raising `max_repeated_values` above
/// `max_pairs` has no effect unless `max_pairs` is also raised.
///
/// # Examples
///
/// ```
/// # fn main() {
/// # #[cfg(feature = "query")] {
/// use routerama::query::{FromQuery, QueryLimits};
///
/// #[derive(routerama::query::FromQuery)]
/// struct Search {
///     q: String,
/// }
///
/// let limits = QueryLimits {
///     max_query_length: 3,
///     ..QueryLimits::DEFAULT
/// };
/// assert!(Search::from_query_with("q=rust", limits).is_err());
/// # }
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(clippy::struct_field_names, reason = "the max_ prefix makes each public limit unambiguous")]
pub struct QueryLimits {
    /// Maximum encoded input length in bytes.
    pub max_query_length: usize,
    /// Maximum number of non-empty query pairs accepted during parsing.
    pub max_pairs: usize,
    /// Maximum combined decoded key and value length in bytes across all pairs.
    pub max_decoded_length: usize,
    /// Maximum number of values accepted by any single repeated field.
    ///
    /// Because every value comes from a query pair, each repeated field is also
    /// bounded by [`max_pairs`](Self::max_pairs).
    pub max_repeated_values: usize,
    /// Maximum encoded output length in bytes during query production.
    pub max_encoded_length: usize,
}

impl QueryLimits {
    /// Conservative limits suitable for untrusted HTTP request query strings.
    ///
    /// Defaults balance common web API queries against allocation and CPU
    /// amplification from untrusted inputs:
    ///
    /// - `max_query_length`: 16 KiB (16,384 bytes) of raw encoded input,
    ///   matching typical HTTP request-target budgets.
    /// - `max_pairs`: 256 non-empty `key=value` pairs, bounding per-pair
    ///   dispatch work.
    /// - `max_decoded_length`: 64 KiB (65,536 bytes) of combined decoded keys
    ///   and values, capping total decoding allocations.
    /// - `max_repeated_values`: 256 values per repeated `Vec` field, matching
    ///   `max_pairs` so a single repeated parameter cannot exceed the pair cap.
    /// - `max_encoded_length`: 64 KiB (65,536 bytes) of produced output,
    ///   matching `max_decoded_length` so outbound query strings remain
    ///   bounded.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "query")] {
    /// use routerama::query::{FromQuery, QueryLimits, ToQuery};
    ///
    /// #[derive(FromQuery, ToQuery)]
    /// struct Filter {
    ///     #[query(rename = "tag")]
    ///     tags: Vec<String>,
    /// }
    ///
    /// let limits = QueryLimits {
    ///     max_pairs: 10,
    ///     max_repeated_values: 4,
    ///     max_encoded_length: 128,
    ///     ..QueryLimits::DEFAULT
    /// };
    /// let parsed = Filter::from_query_with("tag=a&tag=b", limits).unwrap();
    /// assert_eq!(parsed.to_query_string_with(limits).unwrap(), "tag=a&tag=b");
    /// # }
    /// # }
    /// ```
    pub const DEFAULT: Self = Self {
        max_query_length: 16 * 1024,
        max_pairs: 256,
        max_decoded_length: 64 * 1024,
        max_repeated_values: 256,
        max_encoded_length: 64 * 1024,
    };

    /// Disables all codec resource limits.
    pub const UNLIMITED: Self = Self {
        max_query_length: usize::MAX,
        max_pairs: usize::MAX,
        max_decoded_length: usize::MAX,
        max_repeated_values: usize::MAX,
        max_encoded_length: usize::MAX,
    };
}

impl Default for QueryLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}
