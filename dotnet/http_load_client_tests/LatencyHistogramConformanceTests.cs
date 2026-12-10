// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Text.Json;
using Xunit;

namespace HttpLoad.Tests;

/// <summary>
/// Verifies that .NET follows the shared latency calculation contract.
/// </summary>
public sealed class LatencyHistogramConformanceTests
{
    [Fact]
    public void EmptyHistogramHasNoLatencyValues()
    {
        var histogram = new LatencyHistogram(stripeCount: 1);

        Assert.Null(histogram.Percentile(percentile: 50));
        Assert.Null(histogram.Permille(permille: 999));
        Assert.Null(histogram.Maximum);
        Assert.Equal(0UL, histogram.Count);
    }

    [Fact]
    public void MaximumAndTopPercentileAreExact()
    {
        var histogram = new LatencyHistogram(stripeCount: 1);
        histogram.RecordMicroseconds(128, stripeIndex: 0);

        Assert.Equal(128UL, histogram.Maximum);
        Assert.Equal(128UL, histogram.Percentile(percentile: 100));
    }

    [Fact]
    public void SharedVectorsMatchBucketAndPercentileCalculations()
    {
        var fixturePath = Path.Combine(
            AppContext.BaseDirectory,
            "test_data",
            "latency-conformance.json");
        using var fixture = JsonDocument.Parse(File.ReadAllText(fixturePath));
        var root = fixture.RootElement;

        foreach (var mapping in root.GetProperty("bucketMappings").EnumerateArray())
        {
            var histogram = new LatencyHistogram(stripeCount: 1);
            histogram.RecordMicroseconds(
                mapping.GetProperty("sampleMicroseconds").GetUInt64(),
                stripeIndex: 0);
            histogram.RecordMicroseconds(ulong.MaxValue, stripeIndex: 0);

            Assert.Equal(
                mapping.GetProperty("expectedUpperBoundMicroseconds").GetUInt64(),
                histogram.Percentile(percentile: 50));
        }

        foreach (var addition in root.GetProperty("saturatingAdditions").EnumerateArray())
        {
            Assert.Equal(
                addition.GetProperty("expected").GetUInt64(),
                LatencyHistogram.SaturatingAdd(
                    addition.GetProperty("left").GetUInt64(),
                    addition.GetProperty("right").GetUInt64()));
        }

        var distribution = root.GetProperty("percentileDistribution");
        var distributionHistogram =
            new LatencyHistogram(distribution.GetProperty("stripeCount").GetInt32());
        foreach (var sample in distribution.GetProperty("samples").EnumerateArray())
        {
            distributionHistogram.RecordMicroseconds(
                sample.GetProperty("microseconds").GetUInt64(),
                sample.GetProperty("stripe").GetInt32());
        }

        var expected = distribution.GetProperty("expected");
        Assert.Equal(
            expected.GetProperty("p50Microseconds").GetUInt64(),
            distributionHistogram.Percentile(percentile: 50));
        Assert.Equal(
            expected.GetProperty("p90Microseconds").GetUInt64(),
            distributionHistogram.Percentile(percentile: 90));
        Assert.Equal(
            expected.GetProperty("p95Microseconds").GetUInt64(),
            distributionHistogram.Percentile(percentile: 95));
        Assert.Equal(
            expected.GetProperty("p99Microseconds").GetUInt64(),
            distributionHistogram.Percentile(percentile: 99));
        Assert.Equal(
            expected.GetProperty("p999Microseconds").GetUInt64(),
            distributionHistogram.Permille(permille: 999));
        Assert.Equal(
            expected.GetProperty("maximumMicroseconds").GetUInt64(),
            distributionHistogram.Maximum);
        Assert.Equal(
            expected.GetProperty("samples").GetUInt64(),
            distributionHistogram.Count);
    }
}
