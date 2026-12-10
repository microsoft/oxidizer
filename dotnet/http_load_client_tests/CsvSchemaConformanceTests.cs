// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

using System.Net;
using System.Text.Json;
using Xunit;

namespace HttpLoad.Tests;

/// <summary>
/// Verifies that .NET rows follow the result schema shared with the Rust client.
/// </summary>
public sealed class CsvSchemaConformanceTests
{
    [Fact]
    public void RepresentativeRowMatchesSharedSchema()
    {
        var fixturePath = Path.Combine(
            AppContext.BaseDirectory,
            "test_data",
            "http-client-csv-conformance.json");
        using var fixture = JsonDocument.Parse(File.ReadAllText(fixturePath));
        var root = fixture.RootElement;
        var expectedColumns = root.GetProperty("columns")
            .EnumerateArray()
            .Select(value => value.GetString())
            .ToArray();

        Assert.Equal(expectedColumns, HttpLoad.Program.CsvHeader.Split(','));

        // Distinct values make column insertions and reordering visible in the shared fixture.
        var options = new ScenarioOptions
        {
            Duration = TimeSpan.FromSeconds(2),
            Server = new Uri("https://127.0.0.1:8080"),
            Workers = 2,
            ConcurrencyPerWorker = 3,
            ClientSharing = ClientSharing.Shared,
            Protocol = HttpVersion.Version20,
            Compression = ResponseCompression.Gzip
        };
        var statistics = new Statistics
        {
            Total = 4,
            Success = 3,
            ActualDuration = TimeSpan.FromSeconds(2),
            TotalProcessorTime = TimeSpan.FromSeconds(1),
            TotalBytesAllocated = 1024,
            TotalProcessorCycles = 800,
            LatencyP50Microseconds = 1_000,
            LatencyP90Microseconds = 2_000,
            LatencyP95Microseconds = 3_000,
            LatencyP99Microseconds = 4_000,
            LatencyP999Microseconds = 5_000,
            LatencyMaxMicroseconds = 6_000,
            LatencySamples = 4
        };

        var actual = HttpLoad.Program.FormatCsvLine(
            new DateTime(2000, 1, 2, 3, 4, 5, 6, DateTimeKind.Utc),
            options,
            statistics,
            Example.Json,
            "minimal",
            TimeSpan.FromSeconds(2)).Split(',');
        Assert.Equal(expectedColumns.Length, actual.Length);

        var expected = root.GetProperty("dotnetRow")
            .EnumerateArray()
            .Select(value => value.GetString())
            .ToArray();

        Assert.Equal(expected, actual);
    }

    [Fact]
    public void PopulatedLatencyColumnsMatchSharedHistogram()
    {
        var fixturePath = Path.Combine(
            AppContext.BaseDirectory,
            "test_data",
            "http-client-csv-conformance.json");
        using var fixture = JsonDocument.Parse(File.ReadAllText(fixturePath));
        var root = fixture.RootElement;
        var columns = root.GetProperty("columns")
            .EnumerateArray()
            .Select(value => value.GetString())
            .ToArray();
        var latency = root.GetProperty("populatedLatency");
        var histogram = new LatencyHistogram(stripeCount: 1);
        foreach (var group in latency.GetProperty("sampleGroups").EnumerateArray())
        {
            for (var i = 0; i < group.GetProperty("count").GetInt32(); i++)
            {
                histogram.RecordMicroseconds(
                    group.GetProperty("microseconds").GetUInt64(), stripeIndex: 0);
            }
        }

        var duration = TimeSpan.FromSeconds(1);
        var options = new ScenarioOptions
        {
            Duration = duration,
            Server = new Uri("https://127.0.0.1:8080"),
            Workers = 1,
            ConcurrencyPerWorker = 1
        };
        var statistics = new Statistics
        {
            Total = (int)histogram.Count,
            Success = (int)histogram.Count,
            ActualDuration = duration,
            LatencyP50Microseconds = histogram.Percentile(50),
            LatencyP90Microseconds = histogram.Percentile(90),
            LatencyP95Microseconds = histogram.Percentile(95),
            LatencyP99Microseconds = histogram.Percentile(99),
            LatencyP999Microseconds = histogram.Permille(999),
            LatencyMaxMicroseconds = histogram.Maximum,
            LatencySamples = histogram.Count
        };
        var actual = HttpLoad.Program.FormatCsvLine(
            DateTime.UnixEpoch, options, statistics, Example.HelloWorld, "minimal", duration)
            .Split(',');
        Assert.Equal(columns.Length, actual.Length);

        foreach (var field in latency.GetProperty("expected").EnumerateObject())
        {
            var index = Array.IndexOf(columns, field.Name);
            Assert.True(index >= 0);
            Assert.Equal(field.Value.GetString(), actual[index]);
        }
    }
}
