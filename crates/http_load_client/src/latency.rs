// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Latency distribution recording for the load client.
//!
//! Throughput and mean processor time say how much work a server got through, but they cannot say
//! what a caller experienced: a run that serves most requests quickly and a handful very slowly
//! reports the same mean as one that serves every request at that mean. Comparing serving layers on
//! anything but a uniform workload needs the tail, so every successful measured request is
//! recorded here and reported as percentiles.
//!
//! # What these percentiles do and do not mean
//!
//! In the default closed loop, each task waits for a response before issuing its next request, so
//! results are subject to coordinated omission as the offered load falls when the server slows.
//! With a constant offered rate, arrivals follow the configured schedule and latency starts at the
//! due instant, avoiding coordinated omission relative to that schedule. Neither mode alone makes
//! a synthetic workload equivalent to a production latency objective.

use std::time::Duration;

/// Sub-buckets per power of two. The bucket width is at most `1 / SUB_BUCKET_COUNT` of the
/// octave's lower bound.
const SUB_BUCKET_BITS: u32 = 6;

const SUB_BUCKET_COUNT: u64 = 1 << SUB_BUCKET_BITS;

/// Powers of two covered above the linear region. Larger observations saturate into the last
/// bucket while retaining their exact maximum.
const OCTAVE_COUNT: u64 = 26;

const BUCKET_COUNT: u64 = SUB_BUCKET_COUNT * (OCTAVE_COUNT + 1);

/// Quantiles in the stable result schema: median plus progressively deeper tail levels.
///
/// The exact maximum is reported separately. Changing this set requires a result-schema change
/// and coordinated updates to downstream analysis.
pub const REPORT_QUANTILES: [f64; 5] = [0.50, 0.90, 0.95, 0.99, 0.999];

/// A distribution of request latencies, recorded at microsecond resolution.
///
/// Values are recorded at microsecond resolution and quantiles report an upper bound, so a quoted
/// quantile is never better than the observations represented by its bucket.
#[derive(Debug, Clone)]
pub struct LatencyHistogram {
    // Buckets cover the same count range as the total so merging cannot saturate them first.
    counts: Box<[u64]>,
    count: u64,
    max_micros: u64,
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self {
            counts: vec![0; bucket_count()].into_boxed_slice(),
            count: 0,
            max_micros: 0,
        }
    }
}

impl LatencyHistogram {
    /// Records one observation.
    ///
    /// Latencies beyond the representable range saturate into the final bucket. The recorded
    /// maximum is exact regardless, so a saturating run is still visible in the report.
    pub(crate) fn record(&mut self, latency: Duration) {
        let micros = u64::try_from(latency.as_micros()).unwrap_or(u64::MAX);

        let index = Self::index_of(micros);

        // The layout covers every u64 up to saturation, so the index is always in range.
        self.counts[index] = self.counts[index].saturating_add(1);
        self.count = self.count.saturating_add(1);
        self.max_micros = self.max_micros.max(micros);
    }

    /// Folds another distribution into this one, for combining per-worker results.
    pub(crate) fn merge_from(&mut self, other: &Self) {
        for (own, other) in self.counts.iter_mut().zip(other.counts.iter()) {
            *own = own.saturating_add(*other);
        }

        self.count = self.count.saturating_add(other.count);
        self.max_micros = self.max_micros.max(other.max_micros);
    }

    /// Number of observations recorded.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.count
    }

    /// Whether anything has been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The largest observation, recorded exactly rather than bucketed.
    #[must_use]
    pub fn max(&self) -> Duration {
        Duration::from_micros(self.max_micros)
    }

    /// The smallest recorded value at or above the given quantile, which must be in `0.0..=1.0`.
    ///
    /// Reports the upper bound of the bucket the quantile falls in, so a quoted figure is never
    /// better than what was actually observed. An empty distribution reports zero.
    #[must_use]
    pub fn quantile(&self, quantile: f64) -> Duration {
        if self.count == 0 {
            return Duration::ZERO;
        }

        let quantile = quantile.clamp(0.0, 1.0);

        // Ranking from 1 keeps quantile(0.0) on the first observation rather than before it.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "quantile is clamped to 0.0..=1.0 and count fits the f64 mantissa at any \
                      request volume a load test reaches"
        )]
        let rank = ((quantile * self.count as f64).ceil() as u64).max(1);

        let mut seen = 0_u64;

        for (index, &bucket) in self.counts.iter().enumerate() {
            seen = seen.saturating_add(bucket);

            if seen >= rank {
                return Duration::from_micros(Self::upper_bound_of(index).min(self.max_micros));
            }
        }

        self.max()
    }

    /// Bucket holding the given microsecond value.
    ///
    /// Values below `2^SUB_BUCKET_BITS` have one exact bucket each. Above that, `octave` removes
    /// the value's power-of-two scale and `sub_bucket` selects one of `SUB_BUCKET_COUNT` equal
    /// ranges within the octave. The first logarithmic octave starts after the exact buckets.
    fn index_of(micros: u64) -> usize {
        let index = if micros < SUB_BUCKET_COUNT {
            // Values below the first power of two are counted exactly, one bucket each.
            micros
        } else {
            let magnitude = u64::BITS - 1 - micros.leading_zeros();
            let octave = u64::from(magnitude - SUB_BUCKET_BITS);

            if octave >= OCTAVE_COUNT {
                BUCKET_COUNT - 1
            } else {
                let sub_bucket = (micros >> octave) - SUB_BUCKET_COUNT;

                ((octave + 1) * SUB_BUCKET_COUNT) + sub_bucket
            }
        };

        usize::try_from(index).expect("the layout has far fewer buckets than usize can address")
    }

    /// Largest microsecond value the given bucket can hold.
    ///
    /// This reverses [`Self::index_of`]: restore the shared shifted prefix, then set every bit
    /// discarded by the octave shift. Transition values therefore map to the lower bucket only
    /// when they are still within that bucket's inclusive upper bound.
    fn upper_bound_of(index: usize) -> u64 {
        let index = u64::try_from(index).expect("a bucket ordinal fits in u64 on every target");

        if index < SUB_BUCKET_COUNT {
            return index;
        }

        let octave = (index / SUB_BUCKET_COUNT) - 1;
        let sub_bucket = index % SUB_BUCKET_COUNT;

        // Every value in the bucket shares the same shifted prefix, so the bound is the largest
        // value carrying that prefix.
        ((SUB_BUCKET_COUNT + sub_bucket) << octave) + (1 << octave) - 1
    }
}

/// The layout's bucket count, as a length.
fn bucket_count() -> usize {
    usize::try_from(BUCKET_COUNT).expect("the layout has far fewer buckets than usize can address")
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn empty_histogram_reports_zero() {
        let histogram = LatencyHistogram::default();

        assert!(histogram.is_empty());
        assert_eq!(histogram.count(), 0);
        assert_eq!(histogram.quantile(0.5), Duration::ZERO);
        assert_eq!(histogram.max(), Duration::ZERO);
    }

    #[test]
    fn small_values_are_recorded_exactly() {
        let mut histogram = LatencyHistogram::default();

        for micros in 0..SUB_BUCKET_COUNT {
            histogram.record(Duration::from_micros(micros));
        }

        assert_eq!(histogram.count(), SUB_BUCKET_COUNT);
        assert_eq!(histogram.quantile(0.0), Duration::from_micros(0));
        assert_eq!(
            histogram.quantile(1.0),
            Duration::from_micros(SUB_BUCKET_COUNT - 1)
        );
    }

    #[test]
    fn quantile_never_reports_better_than_observed() {
        let mut histogram = LatencyHistogram::default();

        for micros in [1, 10, 100, 1_000, 10_000, 100_000, 1_000_000] {
            histogram.record(Duration::from_micros(micros));

            let reported = histogram.quantile(1.0);

            assert!(
                reported >= Duration::from_micros(micros),
                "{micros} us reported as {reported:?}"
            );
        }
    }

    #[test]
    fn bucketing_error_stays_within_one_sub_bucket() {
        let mut histogram = LatencyHistogram::default();

        for micros in [64, 99, 1_234, 45_678, 987_654, 12_345_678] {
            histogram.record(Duration::from_micros(micros));

            let reported = u64::try_from(histogram.quantile(1.0).as_micros()).unwrap();
            let error = reported - micros;

            assert!(
                error * SUB_BUCKET_COUNT <= micros,
                "{micros} us reported as {reported} us, error above one sub-bucket"
            );
        }
    }

    #[test]
    fn octave_transitions_have_contiguous_inclusive_bounds() {
        for value in [63, 64, 127, 128, 255, 256, 511, 512, 1_023, 1_024] {
            let index = LatencyHistogram::index_of(value);
            let upper = LatencyHistogram::upper_bound_of(index);

            assert!(upper >= value, "bucket {index} ends before {value}");
            if index > 0 {
                assert!(
                    LatencyHistogram::upper_bound_of(index - 1) < value,
                    "{value} also fits in the preceding bucket"
                );
            }
        }
    }

    #[test]
    fn quantiles_track_a_skewed_distribution() {
        let mut histogram = LatencyHistogram::default();

        for _ in 0..990 {
            histogram.record(Duration::from_micros(100));
        }
        for _ in 0..10 {
            histogram.record(Duration::from_millis(500));
        }

        // The bulk sits at 100 us, so the median must stay there while the tail moves.
        assert!(histogram.quantile(0.5) < Duration::from_micros(200));
        assert!(histogram.quantile(0.999) >= Duration::from_millis(500));
        assert_eq!(histogram.max(), Duration::from_millis(500));
    }

    #[test]
    fn merging_combines_counts_and_maxima() {
        let mut left = LatencyHistogram::default();
        let mut right = LatencyHistogram::default();

        for _ in 0..100 {
            left.record(Duration::from_micros(50));
        }
        for _ in 0..100 {
            right.record(Duration::from_millis(5));
        }

        left.merge_from(&right);

        assert_eq!(left.count(), 200);
        assert_eq!(left.max(), Duration::from_millis(5));
        assert!(left.quantile(0.25) <= Duration::from_micros(50));
        assert!(left.quantile(0.75) >= Duration::from_millis(5));
    }

    #[test]
    fn merging_preserves_bucket_counts_above_u32_range() {
        let mut worker = LatencyHistogram::default();
        worker.record(Duration::from_micros(1));

        // Seed valid repeated observations to keep boundary coverage fast under Miri.
        let observations_per_worker = u32::MAX / 2 + 1;
        worker.counts[LatencyHistogram::index_of(1)] = observations_per_worker.into();
        worker.count = observations_per_worker.into();
        let observations_per_worker = u64::from(observations_per_worker);

        // Each worker fits in a u32 bucket, but the merged percentile ranks exceed that range.
        let mut combined = LatencyHistogram::default();
        for _ in 0..3 {
            combined.merge_from(&worker);
        }
        combined.record(Duration::from_micros(100));

        assert_eq!(combined.count(), observations_per_worker * 3 + 1);
        for quantile in REPORT_QUANTILES {
            assert_eq!(combined.quantile(quantile), Duration::from_micros(1));
        }
        assert_eq!(combined.max(), Duration::from_micros(100));
    }

    #[test]
    fn extreme_values_saturate_without_panicking() {
        let mut histogram = LatencyHistogram::default();

        histogram.record(Duration::from_secs(u64::from(u32::MAX)));

        assert_eq!(histogram.count(), 1);
        assert_eq!(
            histogram.max(),
            Duration::from_secs(u64::from(u32::MAX)),
            "the exact maximum survives even when the bucket saturates"
        );
    }

    #[test]
    fn matches_cross_language_conformance_vectors() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../load_testing/test_data/latency-conformance.json"
        ))
        .unwrap();

        for mapping in fixture["bucketMappings"].as_array().unwrap() {
            let sample = mapping["sampleMicroseconds"].as_u64().unwrap();
            let expected = mapping["expectedUpperBoundMicroseconds"].as_u64().unwrap();

            assert_eq!(
                LatencyHistogram::upper_bound_of(LatencyHistogram::index_of(sample)),
                expected
            );
        }

        for addition in fixture["saturatingAdditions"].as_array().unwrap() {
            let left = addition["left"].as_u64().unwrap();
            let right = addition["right"].as_u64().unwrap();
            let expected = addition["expected"].as_u64().unwrap();

            assert_eq!(left.saturating_add(right), expected);
        }

        let distribution = &fixture["percentileDistribution"];
        let mut histogram = LatencyHistogram::default();
        for sample in distribution["samples"].as_array().unwrap() {
            histogram.record(Duration::from_micros(
                sample["microseconds"].as_u64().unwrap(),
            ));
        }

        let expected = &distribution["expected"];
        assert_eq!(
            histogram.quantile(0.50).as_micros(),
            u128::from(expected["p50Microseconds"].as_u64().unwrap())
        );
        assert_eq!(
            histogram.quantile(0.90).as_micros(),
            u128::from(expected["p90Microseconds"].as_u64().unwrap())
        );
        assert_eq!(
            histogram.quantile(0.95).as_micros(),
            u128::from(expected["p95Microseconds"].as_u64().unwrap())
        );
        assert_eq!(
            histogram.quantile(0.99).as_micros(),
            u128::from(expected["p99Microseconds"].as_u64().unwrap())
        );
        assert_eq!(
            histogram.quantile(0.999).as_micros(),
            u128::from(expected["p999Microseconds"].as_u64().unwrap())
        );
        assert_eq!(
            histogram.max().as_micros(),
            u128::from(expected["maximumMicroseconds"].as_u64().unwrap())
        );
        assert_eq!(histogram.count(), expected["samples"].as_u64().unwrap());
    }
}
