// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Diagnostics;
using System.Numerics;

namespace HttpLoad;

/// <summary>
/// Collects successful request latencies in bounded logarithmic buckets.
/// </summary>
/// <remarks>
/// Durations are converted to whole microseconds and mapped into independently
/// writable stripes selected by thread index. A snapshot saturatingly combines
/// each bucket across stripes and reports its inclusive upper bound at the
/// requested nearest-rank position. The mapping remains equivalent to the Rust
/// implementation and the shared conformance vectors.
/// </remarks>
internal sealed class LatencyHistogram
{
    // Ref: load_testing/docs/implementation.md, "Measurement and results".
    private const int SubBucketBits = 6;
    private const int SubBucketCount = 1 << SubBucketBits;
    // The bounded layout matches the Rust histogram while retaining the exact maximum separately.
    private const int OctaveCount = 26;
    private const int BucketCount = SubBucketCount * (OctaveCount + 1);
    private const uint PercentScale = 100;
    private const uint PermilleScale = 1000;

    private static int s_nextThreadIndex;

    [ThreadStatic]
    private static bool t_threadIndexAssigned;

    [ThreadStatic]
    private static int t_threadIndex;

    private readonly long[][] _stripes;
    private long _maxMicroseconds;

    public LatencyHistogram(int stripeCount)
    {
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(stripeCount);

        _stripes = new long[stripeCount][];
        for (var i = 0; i < stripeCount; i++)
        {
            _stripes[i] = new long[BucketCount];
        }
    }

    public void RecordElapsed(long startTimestamp, long endTimestamp)
    {
        var elapsed = Stopwatch.GetElapsedTime(startTimestamp, endTimestamp);
        var latencyUs = elapsed.Ticks <= 0
            ? 0UL
            : (ulong)(elapsed.Ticks / TimeSpan.TicksPerMicrosecond);
        var stripeIndex = (uint)GetThreadIndex() % (uint)_stripes.Length;

        RecordMicrosecondsUnchecked(latencyUs, (int)stripeIndex);
    }

    internal void RecordMicroseconds(ulong latencyMicroseconds, int stripeIndex)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(stripeIndex);
        if (stripeIndex >= _stripes.Length)
        {
            throw new ArgumentOutOfRangeException(nameof(stripeIndex));
        }

        RecordMicrosecondsUnchecked(latencyMicroseconds, stripeIndex);
    }

    private void RecordMicrosecondsUnchecked(ulong latencyMicroseconds, int stripeIndex)
    {
        var bucketIndex = GetBucketIndex(latencyMicroseconds);
        Interlocked.Increment(ref _stripes[stripeIndex][bucketIndex]);
        RecordMaximum(latencyMicroseconds);
    }

    public ulong? Percentile(uint percentile)
    {
        if (percentile is < 1 or > PercentScale)
        {
            throw new ArgumentOutOfRangeException(nameof(percentile));
        }

        ulong total = 0;
        for (var bucketIndex = 0; bucketIndex < BucketCount; bucketIndex++)
        {
            total = SaturatingAdd(total, GetBucketCount(bucketIndex));
        }

        if (total == 0)
        {
            return null;
        }

        return Quantile(percentile, PercentScale, total, ReadMaximum());
    }

    public ulong? Permille(uint permille)
    {
        if (permille is < 1 or > PermilleScale)
        {
            throw new ArgumentOutOfRangeException(nameof(permille));
        }

        var total = Count;
        return total == 0 ? null : Quantile(permille, PermilleScale, total, ReadMaximum());
    }

    public ulong Count
    {
        get
        {
            ulong total = 0;
            for (var bucketIndex = 0; bucketIndex < BucketCount; bucketIndex++)
            {
                total = SaturatingAdd(total, GetBucketCount(bucketIndex));
            }

            return total;
        }
    }

    public ulong? Maximum => Count == 0 ? null : ReadMaximum();

    private ulong Quantile(uint numerator, uint denominator, ulong total, ulong maximum)
    {
        var rank = (ulong)(((UInt128)total * numerator + denominator - 1) / denominator);
        ulong cumulativeCount = 0;

        for (var bucketIndex = 0; bucketIndex < BucketCount; bucketIndex++)
        {
            cumulativeCount = SaturatingAdd(cumulativeCount, GetBucketCount(bucketIndex));
            if (cumulativeCount >= rank)
            {
                return Math.Min(GetBucketUpperBound(bucketIndex), maximum);
            }
        }

        throw new InvalidOperationException("A nonempty histogram must contain its percentile rank.");
    }

    private ulong ReadMaximum() => unchecked((ulong)Volatile.Read(ref _maxMicroseconds));

    private void RecordMaximum(ulong value)
    {
        var observed = Volatile.Read(ref _maxMicroseconds);
        while (value > unchecked((ulong)observed))
        {
            var replacement = unchecked((long)value);
            var previous = Interlocked.CompareExchange(ref _maxMicroseconds, replacement, observed);
            if (previous == observed)
            {
                return;
            }

            observed = previous;
        }
    }

    private ulong GetBucketCount(int bucketIndex)
    {
        ulong count = 0;
        foreach (var stripe in _stripes)
        {
            count = SaturatingAdd(count, (ulong)Interlocked.Read(ref stripe[bucketIndex]));
        }

        return count;
    }

    private static int GetThreadIndex()
    {
        if (!t_threadIndexAssigned)
        {
            // The index only distributes writes among independent stripes; no ordering is required.
            t_threadIndex = Interlocked.Increment(ref s_nextThreadIndex) - 1;
            t_threadIndexAssigned = true;
        }

        return t_threadIndex;
    }

    private static int GetBucketIndex(ulong value)
    {
        if (value < SubBucketCount)
        {
            return (int)value;
        }

        var exponent = 63 - BitOperations.LeadingZeroCount(value);
        var octave = exponent - SubBucketBits;
        if (octave >= OctaveCount)
        {
            return BucketCount - 1;
        }

        var subBucket = (value >> octave) - SubBucketCount;
        return (octave + 1) * SubBucketCount + (int)subBucket;
    }

    private static ulong GetBucketUpperBound(int index)
    {
        if (index < SubBucketCount)
        {
            return (ulong)index;
        }

        var octave = (index / SubBucketCount) - 1;
        var subBucket = index % SubBucketCount;
        return ((ulong)(SubBucketCount + subBucket) << octave) + (1UL << octave) - 1;
    }

    internal static ulong SaturatingAdd(ulong left, ulong right)
    {
        var result = left + right;
        return result < left ? ulong.MaxValue : result;
    }
}
